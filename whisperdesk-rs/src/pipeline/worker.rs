//! Processo worker: extração → planejamento → transcrição chunk a chunk, com retomada e escada de fallback.
//!
//! Roda como o mesmo executável com `--worker <job_id>`. Eventos saem como linhas JSON no stdout
//! (`{"kind": ..., "payload": ...}`); uma linha "cancel" (ou o fim do stdin) pede o cancelamento.
//! Todo o estado durável fica no journal SQLite.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use rusqlite::types::Value as SqlValue;
use serde_json::{json, Map, Value};

use super::hallucination::clean_segments;
use super::journal::{ChunkMeta, Heartbeat, Journal, JobRow};
use super::media::{self, AudioError};
use super::models::{self, estimate_vram_mb, NO_TRANSLATE};
use super::planner::{self, SR};
use super::segmenter::resegment;
use super::types::{DecodedSegment, RawWord, WorkSegment};
use super::vad::VadOptions;
use super::whisper::{TranscribeOptions, WhisperModel};
use super::{diarize, refine, CANCELLED};

static OOM_PATTERNS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)out of memory|CUBLAS_STATUS_ALLOC_FAILED|CUDNN_STATUS_ALLOC_FAILED|cudaErrorMemoryAllocation|CUDA_ERROR_OUT_OF_MEMORY|std::bad_alloc").unwrap()
});
static GPU_RUNTIME_PATTERNS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)cublas|cudnn|cudart|nvrtc|CUDA driver|no CUDA-capable device|Library .* is not found|CUDA failed with error|CUDA_ERROR|unsupported compute type|device kernel image is invalid").unwrap()
});

const PROGRESS_INTERVAL_S: f64 = 0.4;
const MAX_CONSECUTIVE_CHUNK_FAILURES: usize = 3;

// ----------------------------------------------------------------------------- eventos
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

pub fn stdout_emitter() -> Emit {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    Arc::new(move |kind: &str, payload: Value| {
        if kind == "log" {
            log::info!("{}", payload.as_str().unwrap_or(&payload.to_string()));
        }
        let line = json!({"kind": kind, "payload": payload}).to_string();
        let mut o = out.lock();
        let _ = writeln!(o, "{line}");
        let _ = o.flush();
    })
}

pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<media::Cancelled>().is_some() || e.to_string() == CANCELLED || e.to_string().contains("download cancelado")
}

fn cancelled() -> anyhow::Error {
    anyhow!(CANCELLED)
}

// ----------------------------------------------------------------------------- CPU
/// Threads do CTranslate2 na CPU: `WD_CPU_THREADS` (para medições) ou o padrão de [`default_cpu_threads`].
pub fn cpu_threads() -> usize {
    if let Some(n) = std::env::var("WD_CPU_THREADS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|&n| n > 0) {
        return n;
    }
    default_cpu_threads(num_cpus::get_physical(), num_cpus::get())
}

/// Um thread por núcleo físico, até 16. Medido num Ryzen 9 7950X3D (16 núcleos, 32 threads), áudio de
/// 60 s em int8: o SMT não ajuda e passar dos núcleos físicos piora (medium: 1,59x com 16 threads e
/// 1,20x com 30). Se a contagem de núcleos físicos falhar (0), usa a metade dos lógicos.
pub fn default_cpu_threads(physical: usize, logical: usize) -> usize {
    let n = if physical > 0 { physical } else { logical / 2 };
    n.clamp(1, 16)
}

// ----------------------------------------------------------------------------- GPU
pub fn free_vram_mb() -> Option<i64> {
    let nvml = nvml_wrapper::Nvml::init().ok()?;
    let d = nvml.device_by_index(0).ok()?;
    Some((d.memory_info().ok()?.free >> 20) as i64)
}

/// Tipos de computação CUDA suportados (equivalente a `ctranslate2.get_supported_compute_types("cuda")`).
fn cuda_compute_types() -> Vec<&'static str> {
    let cc = nvml_wrapper::Nvml::init()
        .ok()
        .and_then(|n| n.device_by_index(0).ok().and_then(|d| d.cuda_compute_capability().ok()))
        .map(|c| c.major * 10 + c.minor)
        .unwrap_or(70);
    let mut t = vec!["float32"];
    if cc >= 61 {
        t.push("int8");
        t.push("int8_float32");
    }
    if cc >= 70 {
        t.push("float16");
        t.push("int8_float16");
    }
    if cc >= 80 {
        t.push("bfloat16");
        t.push("int8_bfloat16");
    }
    t
}

fn cuda_device_count() -> Result<i32> {
    if !crate::runtime::cuda_libs_ready() {
        return Err(anyhow!("bibliotecas CUDA (cuBLAS) não encontradas"));
    }
    if !cfg!(feature = "cuda") {
        return Err(anyhow!("build sem suporte a CUDA"));
    }
    let nvml = nvml_wrapper::Nvml::init().map_err(|e| anyhow!("NVML: {e}"))?;
    Ok(nvml.device_count().map_err(|e| anyhow!("NVML: {e}"))? as i32)
}

// ----------------------------------------------------------------------------- Engine
#[derive(Clone, Debug, PartialEq)]
pub struct Rung {
    pub device: &'static str,
    pub compute: &'static str,
    pub batch: usize,
    pub beam: usize,
}

/// Mantém exatamente um modelo carregado e desce uma escada determinística sob OOM.
/// batch == 0 ⇒ decodificação sequencial. O modelo nunca muda; só precisão, batch e dispositivo.
pub struct Engine {
    model_path: PathBuf,
    model_size: String,
    emit: Emit,
    beam: usize,
    vad: bool,
    temperatures: Vec<f64>,
    /// Vocabulário do usuário ([`super::vocabulary`]).
    hotwords: Option<String>,
    pub ladder: Vec<Rung>,
    pub rung: usize,
    model: Option<WhisperModel>,
    loaded_key: Option<(&'static str, &'static str)>,
}

impl Engine {
    pub fn new(model_path: PathBuf, model_size: &str, cfg: &Map<String, Value>, prefer_gpu: bool, emit: Emit) -> Self {
        let beam = cfg.get("beam_size").and_then(|v| v.as_i64()).filter(|&b| b > 0).unwrap_or(5).max(1) as usize;
        let vad = cfg.get("vad_filter").and_then(|v| v.as_bool()).unwrap_or(true);
        let t0 = cfg.get("temperature").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let mut temps: Vec<f64> = vec![(t0 * 100.0).round() / 100.0];
        for t in [0.2, 0.4, 0.6, 0.8, 1.0] {
            if t > t0 && !temps.contains(&t) {
                temps.push(t);
            }
        }
        temps.sort_by(|a, b| a.partial_cmp(b).unwrap());
        temps.dedup();
        let wanted = cfg.get("compute_type").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("float16").to_string();
        let mut e = Self {
            model_path,
            model_size: model_size.to_string(),
            emit,
            beam,
            vad,
            temperatures: temps,
            hotwords: super::vocabulary::hotwords(cfg),
            ladder: Vec::new(),
            rung: 0,
            model: None,
            loaded_key: None,
        };
        e.ladder = e.build_ladder(prefer_gpu, &wanted);
        e
    }

    fn build_ladder(&self, prefer_gpu: bool, wanted: &str) -> Vec<Rung> {
        let b = self.beam;
        let r = |device, compute, batch, beam| Rung { device, compute, batch, beam };
        let cpu = vec![r("cpu", "int8", 0, b)];
        if !prefer_gpu {
            return cpu;
        }
        match cuda_device_count() {
            Ok(n) if n >= 1 => {}
            Ok(_) => {
                (self.emit)("log", json!("Nenhuma GPU CUDA utilizável detectada; usando CPU."));
                return cpu;
            }
            Err(e) => {
                (self.emit)("log", json!(format!("Runtime CUDA indisponível ({e}); usando CPU.")));
                return cpu;
            }
        }
        let types = cuda_compute_types();
        let mut rungs = Vec::new();
        if types.contains(&"float16") && wanted == "float16" {
            rungs.push(r("cuda", "float16", 16, b));
            rungs.push(r("cuda", "float16", 8, b));
        }
        if types.contains(&"int8_float16") && (wanted == "float16" || wanted == "int8_float16") {
            rungs.extend([r("cuda", "int8_float16", 4, b), r("cuda", "int8_float16", 0, b), r("cuda", "int8_float16", 0, 1)]);
        } else if types.contains(&"int8") {
            rungs.extend([r("cuda", "int8", 4, b), r("cuda", "int8", 0, b), r("cuda", "int8", 0, 1)]);
        } else if types.contains(&"float32") {
            rungs.extend([r("cuda", "float32", 4, b), r("cuda", "float32", 0, 1)]);
        }
        if !self.vad {
            let mut seen = Vec::new();
            let mut seq = Vec::new();
            for x in rungs {
                let k = (x.device, x.compute, x.beam);
                if !seen.contains(&k) {
                    seen.push(k);
                    seq.push(Rung { batch: 0, ..x });
                }
            }
            rungs = seq;
        }
        rungs.extend(cpu.clone());
        if let Some(free) = free_vram_mb() {
            let fitting: Vec<Rung> = rungs
                .iter()
                .filter(|x| x.device == "cpu" || estimate_vram_mb(&self.model_size, x.compute, x.batch as i64) as f64 <= free as f64 * 0.95)
                .cloned()
                .collect();
            if !fitting.is_empty() && fitting[0] != rungs[0] {
                (self.emit)("log", json!(format!("VRAM livre {free} MB: iniciando em {}/batch {}.", fitting[0].compute, fitting[0].batch)));
            }
            rungs = if fitting.is_empty() { cpu } else { fitting };
        }
        rungs
    }

    pub fn step(&self) -> &Rung {
        &self.ladder[self.rung]
    }

    pub fn describe(&self) -> String {
        let s = self.step();
        let mode = if s.batch > 0 { format!("batch {}", s.batch) } else { "sequencial".into() };
        format!("{} · {} · {} · beam {}", s.device.to_uppercase(), s.compute, mode, s.beam)
    }

    fn unload(&mut self) {
        self.model = None;
        self.loaded_key = None;
    }

    pub fn close(&mut self) {
        self.unload();
    }

    fn ensure_loaded(&mut self) -> Result<()> {
        let s = self.step().clone();
        let key = (s.device, s.compute);
        if self.loaded_key == Some(key) && self.model.is_some() {
            return Ok(());
        }
        self.unload();
        (self.emit)("log", json!(format!("Carregando modelo {} em {}/{}…", self.model_size, s.device, s.compute)));
        let t0 = Instant::now();
        let threads = if s.device == "cpu" { cpu_threads() } else { 0 };
        self.model = Some(WhisperModel::load(&self.model_path, s.device, s.compute, threads)?);
        self.loaded_key = Some(key);
        (self.emit)(
            "engine",
            json!({"device": s.device, "compute_type": s.compute, "batch": s.batch, "label": self.describe(),
                   "load_s": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0}),
        );
        Ok(())
    }

    pub fn degrade(&mut self, reason: &str) -> bool {
        if self.rung + 1 >= self.ladder.len() {
            return false;
        }
        self.rung += 1;
        self.unload();
        (self.emit)("degraded", json!({"reason": reason, "label": self.describe(), "device": self.step().device}));
        true
    }

    pub fn degrade_to_cpu(&mut self, reason: &str) -> bool {
        if self.step().device == "cpu" {
            return false;
        }
        while self.step().device != "cpu" && self.rung + 1 < self.ladder.len() {
            self.rung += 1;
        }
        self.unload();
        (self.emit)("degraded", json!({"reason": reason, "label": self.describe(), "device": self.step().device}));
        true
    }

    fn common(&self, language: Option<&str>, task: &str, beam: usize, prompt: Option<&str>) -> TranscribeOptions {
        TranscribeOptions {
            language: language.map(String::from),
            task: task.to_string(),
            beam_size: beam,
            word_timestamps: true,
            temperatures: self.temperatures.clone(),
            compression_ratio_threshold: Some(2.4),
            log_prob_threshold: Some(-1.0),
            no_speech_threshold: Some(0.6),
            initial_prompt: prompt.map(String::from),
            hotwords: self.hotwords.clone(),
            ..Default::default()
        }
    }

    pub fn transcribe(
        &mut self,
        audio: &[f32],
        language: Option<&str>,
        task: &str,
        prompt: Option<&str>,
        on_seg: &mut dyn FnMut(&DecodedSegment),
        cancel: &AtomicBool,
    ) -> Result<(Vec<DecodedSegment>, super::whisper::TranscriptionInfo)> {
        self.ensure_loaded()?;
        let s = self.step().clone();
        let mut o = self.common(language, task, s.beam, prompt);
        let vad = VadOptions { min_silence_duration_ms: 500, speech_pad_ms: 200, ..Default::default() };
        let mut cb = |seg: &DecodedSegment| -> Result<()> {
            on_seg(seg);
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            Ok(())
        };
        let m = self.model.as_ref().unwrap();
        if s.batch > 0 {
            o.vad = Some(vad);
            m.transcribe_batched(audio, s.batch, &o, &mut cb)
        } else {
            o.condition_on_previous_text = false;
            o.hallucination_silence_threshold = Some(2.0);
            o.vad = if self.vad { Some(vad) } else { None };
            m.transcribe_sequential(audio, &o, &mut cb)
        }
    }

    /// Executa `f` no modelo carregado, descendo a escada (OOM / falha do runtime da GPU) quando preciso.
    pub fn call<T>(&mut self, mut f: impl FnMut(&WhisperModel) -> Result<T>) -> Result<T> {
        loop {
            self.ensure_loaded()?;
            match f(self.model.as_ref().unwrap()) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    if !is_cancelled(&e) && self.recover(&e, "") {
                        continue;
                    }
                    return Err(e);
                }
            }
        }
    }

    /// Trata um erro de decodificação: true ⇒ o degrau mudou e vale tentar de novo.
    fn recover(&mut self, e: &anyhow::Error, what: &str) -> bool {
        let msg = format!("{e:#}");
        if OOM_PATTERNS.is_match(&msg) {
            return self.degrade(&format!("memória insuficiente{what} ({})", trunc(&msg, 120)));
        }
        if self.step().device == "cuda" && GPU_RUNTIME_PATTERNS.is_match(&msg) {
            return self.degrade_to_cpu(&format!("falha do runtime da GPU ({})", trunc(&msg, 160)));
        }
        false
    }
}

// ----------------------------------------------------------------------------- revisão em lote
/// Beam da revisão: um pouco mais largo que o da transcrição, que já errou nesses trechos.
fn refine_beam(beam: usize) -> usize {
    if beam >= 5 {
        8
    } else {
        beam
    }
}

/// `RefineBackend` sobre o Engine: lotes do tamanho que a transcrição usa na mesma memória
/// (janelas × beam constante), encoder uma vez por lote, decodificações em lote.
pub struct EngineRefiner<'a> {
    eng: &'a mut Engine,
    language: Option<String>,
    task: String,
    enc: Option<super::whisper::EncodedWindows>,
    /// teto local, reduzido à metade em OOM antes de descer a escada do Engine
    cap: usize,
}

impl<'a> EngineRefiner<'a> {
    pub fn new(eng: &'a mut Engine, language: Option<String>, task: &str) -> Self {
        Self { eng, language, task: task.to_string(), enc: None, cap: usize::MAX }
    }

    fn natural_batch(&self) -> usize {
        let s = self.eng.step();
        let beam = refine_beam(s.beam).max(1);
        if s.device != "cuda" {
            1
        } else if s.batch == 0 {
            (4 * s.beam / beam).max(1)
        } else {
            (s.batch * s.beam / beam).max(1)
        }
    }
}

impl refine::RefineBackend for EngineRefiner<'_> {
    fn batch_size(&self) -> usize {
        self.natural_batch().min(self.cap)
    }

    fn encode(&mut self, audios: &[&[f32]]) -> Result<()> {
        self.enc = None;
        self.eng.ensure_loaded()?;
        let m = self.eng.model.as_ref().unwrap();
        self.enc = Some(m.encode_windows(audios, self.language.as_deref(), &self.task)?);
        Ok(())
    }

    fn decode(&mut self, prompts: &[(Option<&str>, Option<&str>)]) -> Result<Vec<super::whisper::WindowDecode>> {
        let ew = self.enc.as_ref().ok_or_else(|| anyhow!("decode sem encode"))?;
        let beam = refine_beam(self.eng.step().beam);
        self.eng.model.as_ref().ok_or_else(|| anyhow!("modelo descarregado"))?.decode_windows(ew, prompts, beam)
    }

    fn recover(&mut self, e: &anyhow::Error) -> bool {
        self.enc = None;
        let msg = format!("{e:#}");
        if OOM_PATTERNS.is_match(&msg) && self.batch_size() > 1 {
            self.cap = (self.batch_size() / 2).max(1);
            (self.eng.emit)("log", json!(format!("Revisão: memória insuficiente; lotes de {} janelas.", self.cap)));
            return true;
        }
        let ok = self.eng.recover(e, " na revisão");
        if ok {
            self.cap = usize::MAX;
        }
        ok
    }
}

fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Converte para ms globais (a partir de amostras inteiras) e aplica a posse por ponto médio.
pub fn owned_segments(raw: &[DecodedSegment], start_sample: i64, end_sample: i64, decode_start: i64) -> Vec<WorkSegment> {
    let sr = SR as i64;
    let mut out = Vec::new();
    for s in raw {
        let mut words = Vec::new();
        for w in &s.words {
            let gs = decode_start + (w.start * sr as f64).round_ties_even() as i64;
            let mut ge = decode_start + (w.end * sr as f64).round_ties_even() as i64;
            if ge < gs {
                ge = gs;
            }
            let mid = (gs + ge).div_euclid(2);
            if start_sample <= mid && mid < end_sample {
                words.push(RawWord { start_ms: gs * 1000 / sr, end_ms: ge * 1000 / sr, word: w.word.clone(), prob: w.probability });
            }
        }
        if words.is_empty() {
            continue;
        }
        let text: String = words.iter().map(|w| w.word.as_str()).collect::<String>().trim().to_string();
        if text.is_empty() {
            continue;
        }
        out.push(WorkSegment {
            start_ms: words[0].start_ms,
            end_ms: words.last().unwrap().end_ms.max(words[0].start_ms + 1),
            text,
            words,
            avg_logprob: Some(s.avg_logprob),
            no_speech_prob: Some(s.no_speech_prob),
            compression_ratio: Some(s.compression_ratio),
            speaker: None,
        });
    }
    out
}

fn fmt_s(samples: i64) -> String {
    let s = samples / SR as i64;
    format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

fn setup_logging(log_dir: &Path, job_id: &str) {
    let _ = std::fs::create_dir_all(log_dir);
    crate::logging::init_file(&log_dir.join(format!("worker-{job_id}.log")));
}

fn text(v: &str) -> SqlValue {
    SqlValue::Text(v.to_string())
}

// ----------------------------------------------------------------------------- entrada
/// Ponto de entrada do processo worker (`--worker <job_id>`). Retorna o código de saída.
pub fn main_worker(job_id: &str) -> i32 {
    crate::runtime::prepare();
    setup_logging(&crate::paths::logs_dir(), job_id);
    let emit = stdout_emitter();
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let c = cancel.clone();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                match line {
                    Ok(l) if l.trim() == "cancel" => c.store(true, Ordering::Relaxed),
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            // stdin fechado: a UI saiu — pausa com segurança (o job é retomável).
            c.store(true, Ordering::Relaxed);
        });
    }
    run_job(job_id, &crate::paths::journal_path(), &crate::paths::models_dir(), emit, &cancel);
    0
}

pub fn run_job(job_id: &str, db_path: &Path, models_dir: &Path, emit: Emit, cancel: &AtomicBool) {
    let j = match Journal::open(db_path) {
        Ok(j) => j,
        Err(e) => {
            emit("error", json!({"code": "JOURNAL", "message": e.to_string()}));
            return;
        }
    };
    let pid = std::process::id() as i64;
    if !j.claim(job_id, pid, 30.0).unwrap_or(false) {
        emit("error", json!({"code": "JOB_LOCKED", "message": "Este job já está sendo processado por outra instância."}));
        return;
    }
    let res = {
        let _awake = media::KeepAwake::new();
        let _hb = Heartbeat::start(db_path, job_id, pid, Duration::from_secs(5));
        run(&j, job_id, models_dir, &emit, cancel)
    };
    if let Err(e) = res {
        if is_cancelled(&e) {
            let _ = j.set_state(job_id, "PAUSED", None, &[]);
            emit("paused", Value::Null);
        } else if let Some(ae) = e.downcast_ref::<AudioError>() {
            log::error!("AudioError: {ae}");
            let _ = j.set_state(job_id, "FAILED", Some(&format!("{}: {}", ae.code, ae.message)), &[]);
            emit("error", json!({"code": ae.code, "message": ae.message}));
        } else {
            let tb = format!("{e:?}");
            log::error!("Falha no job:\n{tb}");
            let tail: String = tb.chars().rev().take(4000).collect::<Vec<_>>().into_iter().rev().collect();
            let _ = j.set_state(job_id, "FAILED", Some(&tail), &[]);
            emit("error", json!({"code": "RuntimeError", "message": e.to_string()}));
        }
    }
    j.release(job_id, pid);
}

fn job_of(j: &Journal, id: &str) -> Result<JobRow> {
    j.job(id)?.ok_or_else(|| anyhow!("job {id} não encontrado"))
}

fn done_payload(j: &Journal, job_id: &str, failed: usize, language: Option<String>) -> Value {
    let st = j.stats(job_id);
    json!({"failed_chunks": failed, "language": language, "audio_s": st.audio_s, "elapsed_s": st.elapsed_s,
           "segments": st.segments, "words": st.words})
}

fn throttled<'a>(emit: &'a Emit, kind: &'static str) -> impl FnMut(f64) + 'a {
    let mut last = Instant::now() - Duration::from_secs(1);
    move |frac: f64| {
        if last.elapsed().as_secs_f64() >= PROGRESS_INTERVAL_S || frac >= 1.0 {
            last = Instant::now();
            emit(kind, json!(frac));
        }
    }
}

fn run(j: &Journal, job_id: &str, models_dir: &Path, emit: &Emit, cancel: &AtomicBool) -> Result<()> {
    let mut job = job_of(j, job_id)?;
    let cfg = job.config();
    let workdir = j.workdir(job_id);
    // a revisão compara a transcrição com o próprio áudio: numa tradução quase todo trecho parece
    // duvidoso (confiança naturalmente menor) e as "sugestões" seriam só outras traduções
    let translating = cfg.get("task").and_then(|v| v.as_str()) == Some("translate");
    let cfg_bool = |k: &str| cfg.get(k).and_then(|v| v.as_bool()).unwrap_or(false) && !(k == "refine" && translating);

    if job.state == "DONE" {
        let want_refine = cfg_bool("refine") && !job.refined;
        let want_diar = cfg_bool("diarize") && !job.diarized;
        if want_refine || want_diar {
            let mut wav: Option<PathBuf> = None;
            let r: Result<()> = (|| {
                let w = job.wav_path.as_ref().map(PathBuf::from).filter(|p| p.is_file());
                let w = match w {
                    Some(w) => w,
                    None => extract_only(&job, &workdir, emit, cancel)?,
                };
                wav = Some(w.clone());
                if want_refine {
                    refine_stage(j, job_id, &w, &cfg, models_dir, emit, cancel, None, false)?;
                }
                if want_diar {
                    diarize_stage(j, job_id, &w, &cfg, models_dir, emit, cancel, false)?;
                }
                Ok(())
            })();
            if let Err(e) = r {
                if is_cancelled(&e) {
                    emit("log", json!("Etapa cancelada; o resultado continua como estava."));
                } else {
                    log::error!("Etapa posterior falhou: {e:?}");
                    emit("warning", json!(format!("Não foi possível concluir a etapa: {e}")));
                }
            }
            drop_wav(wav.as_deref());
        }
        let failed = j.failed_chunks(job_id)?.len();
        emit("done", done_payload(j, job_id, failed, job.detected_language.clone()));
        return Ok(());
    }
    if job.state == "FAILED" {
        j.set_state(job_id, "CREATED", None, &[])?;
        job = job_of(j, job_id)?;
    }

    // ---- EXTRACTING ----
    let wav_ok = job.wav_path.as_ref().map(|p| Path::new(p).is_file()).unwrap_or(false) && job.total_samples.unwrap_or(0) > 0;
    if job.state == "CREATED" || job.state == "EXTRACTING" || !wav_ok {
        j.set_state(job_id, "EXTRACTING", None, &[])?;
        emit("state", json!("EXTRACTING"));
        let info = media::probe(&job.src_path)?;
        let stream = info
            .audio_streams
            .iter()
            .find(|s| s.index == job.audio_stream)
            .cloned()
            .ok_or_else(|| AudioError::new("STREAM_MISSING", format!("A trilha de áudio #{} não existe mais no arquivo.", job.audio_stream)))?;
        let wav = workdir.join("audio.wav");
        emit("log", json!(format!("Extraindo áudio ({})…", stream.describe())));
        let t0 = Instant::now();
        let warning = media::extract_wav(&job.src_path, &wav, &stream, info.duration, cancel, throttled(emit, "extract_progress"), &workdir.join("ffmpeg.log"))?;
        if let Some(w) = warning {
            j.add_warning(job_id, &w)?;
            emit("warning", json!(w));
        }
        let total = hound::WavReader::open(&wav)?.duration() as i64;
        emit("log", json!(format!("Áudio extraído em {:.1}s ({}).", t0.elapsed().as_secs_f64(), fmt_s(total))));
        j.set_state(
            job_id,
            "PLANNING",
            None,
            &[("wav_path", text(&wav.to_string_lossy())), ("total_samples", SqlValue::Integer(total)), ("media_duration", SqlValue::Real(info.duration))],
        )?;
        job = job_of(j, job_id)?;
    }

    // ---- PLANNING ----
    if job.state == "PLANNING" {
        emit("state", json!("PLANNING"));
        let wav = PathBuf::from(job.wav_path.clone().unwrap_or_default());
        let plans = planner::plan_default(&wav, job.total_samples.unwrap_or(0), |f| emit("plan_progress", json!(f)))?;
        j.insert_plan(job_id, &plans)?;
        let forced = plans.iter().filter(|p| p.forced).count();
        let tail = if forced > 0 { format!(", {forced} corte(s) sem pausa (com sobreposição).") } else { ".".into() };
        emit("log", json!(format!("Plano: {} trecho(s){tail}", plans.len())));
        j.set_state(job_id, "TRANSCRIBING", None, &[])?;
        job = job_of(j, job_id)?;
    }

    // ---- TRANSCRIBING ----
    if j.reset_running(job_id)? > 0 {
        emit("log", json!("Retomando a partir do último trecho salvo."));
    }
    if job.state != "TRANSCRIBING" {
        j.set_state(job_id, "TRANSCRIBING", None, &[])?;
    }
    emit("state", json!("TRANSCRIBING"));

    let pending = j.pending_chunks(job_id)?;
    let total_samples = job.total_samples.unwrap_or(1).max(1);
    let wav_path = PathBuf::from(job.wav_path.clone().unwrap_or_default());
    let task = cfg.get("task").and_then(|v| v.as_str()).unwrap_or("transcribe").to_string();
    let size = cfg.get("model_size").and_then(|v| v.as_str()).unwrap_or("large-v3-turbo").to_string();
    if task == "translate" && NO_TRANSLATE.contains(&size.as_str()) {
        let msg = format!("O modelo {size} não suporta tradução; o resultado ficará no idioma original.");
        j.add_warning(job_id, &msg)?;
        emit("warning", json!(msg));
    }
    let prefer_gpu = cfg.get("device").and_then(|v| v.as_str()) == Some("cuda");

    let mut engine: Option<Engine> = None;
    if !pending.is_empty() {
        emit("state", json!("LOADING_MODEL"));
        let mp = models::ensure_model(&size, models_dir, |d, t| emit("download_progress", json!({"done": d, "total": t})), Some(cancel))?;
        engine = Some(Engine::new(mp, &size, &cfg, prefer_gpu, emit.clone()));
        emit("state", json!("TRANSCRIBING"));
    }

    let mut language: Option<String> =
        cfg.get("language").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from).or(job.detected_language.clone());
    let (mut session_audio, mut session_elapsed) = (0.0f64, 0.0f64);
    let mut consecutive_failures = 0usize;

    let loop_res: Result<()> = (|| {
        for chunk in &pending {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let eng = engine.as_mut().unwrap();
            let idx = chunk.idx;
            j.mark_running(job_id, idx)?;
            let decode_start = chunk.start_sample - chunk.pad_left;
            let decode_end = chunk.end_sample + chunk.pad_right;
            let audio = planner::read_wav(&wav_path, decode_start, decode_end)?;
            let chunk_len = chunk.end_sample - chunk.start_sample;
            let base_done = j.done_samples(job_id);
            let (tail_text, tail_lp) = j.previous_tail(job_id, idx);
            let prompt = match (&tail_text, tail_lp) {
                (Some(t), Some(lp)) if !t.is_empty() && lp > -0.5 => Some(t.clone()),
                _ => None,
            };
            let t0 = Instant::now();
            let mut last_emit = Instant::now() - Duration::from_secs(1);
            let alen = audio.len().max(1) as f64;
            let (sa, se) = (session_audio, session_elapsed);
            let mut on_seg = |s: &DecodedSegment| {
                if last_emit.elapsed().as_secs_f64() < PROGRESS_INTERVAL_S {
                    return;
                }
                last_emit = Instant::now();
                let frac = ((s.end * SR as f64) / alen).min(1.0);
                let done = base_done as f64 + frac * chunk_len as f64;
                let el = se + t0.elapsed().as_secs_f64();
                let rtf = if el > 0.0 { (sa + frac * chunk_len as f64 / SR as f64) / el } else { 0.0 };
                emit("progress", json!({"fraction": done / total_samples as f64, "rtf": rtf}));
            };
            let attempt: Result<(Vec<DecodedSegment>, super::whisper::TranscriptionInfo)> = loop {
                match eng.transcribe(&audio, language.as_deref(), &task, prompt.as_deref(), &mut on_seg, cancel) {
                    Ok(r) => break Ok(r),
                    Err(e) if is_cancelled(&e) => break Err(e),
                    Err(e) => {
                        log::warn!("Erro no trecho {idx} em {}: {e:#}", eng.describe());
                        if eng.recover(&e, "") {
                            continue;
                        }
                        break Err(e);
                    }
                }
            };
            let (raw, info) = match attempt {
                Ok(r) => r,
                Err(e) if is_cancelled(&e) => {
                    j.mark_pending(job_id, idx)?;
                    return Err(e);
                }
                Err(e) => {
                    consecutive_failures += 1;
                    j.mark_failed(job_id, idx, &format!("{e:?}"))?;
                    let warn = format!(
                        "Trecho {}–{} falhou: RuntimeError: {}",
                        fmt_s(chunk.start_sample),
                        fmt_s(chunk.end_sample),
                        trunc(&e.to_string(), 200)
                    );
                    emit("warning", json!(warn));
                    if consecutive_failures >= MAX_CONSECUTIVE_CHUNK_FAILURES {
                        return Err(e);
                    }
                    continue;
                }
            };
            consecutive_failures = 0;
            if language.is_none() && !info.language.is_empty() && info.language_probability >= 0.6 {
                language = Some(info.language.clone());
                j.update_fields(job_id, &[("detected_language", text(&info.language))])?;
                emit("language", json!({"code": info.language, "prob": (info.language_probability * 1000.0).round() / 1000.0}));
            }
            let segments = resegment(clean_segments(owned_segments(&raw, chunk.start_sample, chunk.end_sample, decode_start), language.as_deref()));
            let elapsed = t0.elapsed().as_secs_f64();
            let last = segments.last();
            let st = eng.step().clone();
            j.commit_chunk(
                job_id,
                idx,
                &segments,
                &ChunkMeta {
                    device: st.device.into(),
                    compute_type: st.compute.into(),
                    batch_size: st.batch as i64,
                    audio_s: chunk_len as f64 / SR as f64,
                    elapsed_s: elapsed,
                    tail_text: last.map(|l| {
                        let c: Vec<char> = l.text.chars().collect();
                        c[c.len().saturating_sub(200)..].iter().collect()
                    }),
                    tail_logprob: last.and_then(|l| l.avg_logprob),
                },
            )?;
            session_audio += chunk_len as f64 / SR as f64;
            session_elapsed += elapsed;
            let (done, total) = j.progress(job_id);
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
            emit(
                "chunk_done",
                json!({"idx": idx, "done": done, "total": total,
                       "fraction": j.done_samples(job_id) as f64 / total_samples as f64,
                       "rtf": if session_elapsed > 0.0 { session_audio / session_elapsed } else { 0.0 },
                       "segments": segs_json}),
            );
        }
        Ok(())
    })();
    if let Err(e) = loop_res {
        if let Some(mut en) = engine.take() {
            en.close();
        }
        return Err(e);
    }

    let fin: Result<usize> = (|| {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let failed = j.failed_chunks(job_id)?;
        for c in &failed {
            j.add_warning(job_id, &format!("Trecho {}–{} não foi transcrito.", fmt_s(c.start_sample), fmt_s(c.end_sample)))?;
        }
        if cfg_bool("refine") && !job_of(j, job_id)?.refined {
            refine_stage(j, job_id, &wav_path, &cfg, models_dir, emit, cancel, engine.as_mut(), true)?;
        }
        Ok(failed.len())
    })();
    if let Some(mut en) = engine.take() {
        en.close();
    }
    let failed = fin?;
    if cfg_bool("diarize") && !job_of(j, job_id)?.diarized {
        diarize_stage(j, job_id, &wav_path, &cfg, models_dir, emit, cancel, true)?;
    }
    j.set_state(job_id, "DONE", None, &[])?;
    drop_wav(Some(&wav_path));
    emit("done", done_payload(j, job_id, failed, language));
    Ok(())
}

/// O resultado vive no journal; o WAV de trabalho pode ter vários GB.
fn drop_wav(path: Option<&Path>) {
    if let Some(p) = path {
        if p.is_file() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Reextrai o áudio de um job concluído (o WAV de trabalho é apagado ao fim).
fn extract_only(job: &JobRow, workdir: &Path, emit: &Emit, cancel: &AtomicBool) -> Result<PathBuf> {
    if !Path::new(&job.src_path).is_file() {
        return Err(AudioError::new("SOURCE_MISSING", "O arquivo original não foi encontrado; não é possível identificar falantes.").into());
    }
    emit("state", json!("EXTRACTING"));
    let info = media::probe(&job.src_path)?;
    let stream = info
        .audio_streams
        .iter()
        .find(|s| s.index == job.audio_stream)
        .cloned()
        .ok_or_else(|| AudioError::new("STREAM_MISSING", format!("A trilha de áudio #{} não existe mais no arquivo.", job.audio_stream)))?;
    let wav = workdir.join("audio.wav");
    media::extract_wav(&job.src_path, &wav, &stream, info.duration, cancel, |f| emit("extract_progress", json!(f)), &workdir.join("ffmpeg.log"))?;
    Ok(wav)
}

/// Revisão contextual dos trechos duvidosos. Uma falha aqui nunca derruba a transcrição: vira aviso.
#[allow(clippy::too_many_arguments)]
fn refine_stage(
    j: &Journal,
    job_id: &str,
    wav: &Path,
    cfg: &Map<String, Value>,
    models_dir: &Path,
    emit: &Emit,
    cancel: &AtomicBool,
    engine: Option<&mut Engine>,
    persist_state: bool,
) -> Result<()> {
    if persist_state {
        j.update_fields(job_id, &[("state", text("REFINING"))])?;
    }
    emit("state", json!("REFINING"));
    let t0 = Instant::now();
    let size = cfg.get("model_size").and_then(|v| v.as_str()).unwrap_or("large-v3-turbo").to_string();
    let mut own: Option<Engine> = None;
    let r: Result<usize> = (|| {
        let eng: &mut Engine = match engine {
            Some(e) => e,
            None => {
                let mp = models::ensure_model(&size, models_dir, |d, t| emit("download_progress", json!({"done": d, "total": t})), Some(cancel))?;
                own = Some(Engine::new(mp, &size, cfg, cfg.get("device").and_then(|v| v.as_str()) == Some("cuda"), emit.clone()));
                emit("state", json!("REFINING"));
                own.as_mut().unwrap()
            }
        };
        let language = cfg
            .get("language")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| j.job(job_id).ok().flatten().and_then(|x| x.detected_language));
        let task = cfg.get("task").and_then(|v| v.as_str()).unwrap_or("transcribe").to_string();
        let mut backend = EngineRefiner::new(eng, language, &task);
        let vocab = super::vocabulary::hotwords(&cfg);
        refine::refine_job(j, job_id, wav, &mut backend, vocab.as_deref(), throttled(emit, "refine_progress"), cancel)
    })();
    if let Some(mut e) = own {
        e.close();
    }
    match r {
        Ok(n) => {
            emit("log", json!(format!("Revisão contextual: {n} sugestão(ões) ({:.1}s).", t0.elapsed().as_secs_f64())));
            emit("suggestions", json!({"count": n}));
            Ok(())
        }
        Err(e) if is_cancelled(&e) => Err(e),
        Err(e) => {
            log::error!("Falha na revisão contextual: {e:?}");
            let msg = format!("Não foi possível revisar os trechos duvidosos: {e}");
            j.add_warning(job_id, &msg)?;
            emit("warning", json!(msg));
            Ok(())
        }
    }
}

/// Identifica os falantes. Uma falha aqui nunca derruba a transcrição: vira aviso.
#[allow(clippy::too_many_arguments)]
fn diarize_stage(
    j: &Journal,
    job_id: &str,
    wav: &Path,
    cfg: &Map<String, Value>,
    models_dir: &Path,
    emit: &Emit,
    cancel: &AtomicBool,
    persist_state: bool,
) -> Result<()> {
    if persist_state {
        j.update_fields(job_id, &[("state", text("DIARIZING"))])?;
    }
    emit("state", json!("DIARIZING"));
    let t0 = Instant::now();
    let r: Result<usize> = (|| {
        let onnx = diarize::ensure_model(models_dir, |d, t| emit("download_progress", json!({"done": d, "total": t})), Some(cancel))?;
        emit("state", json!("DIARIZING"));
        let mut emb = diarize::SpeakerEmbedder::new(&onnx)?;
        let keys = j.segment_keys(job_id)?;
        let n_spk = cfg.get("num_speakers").and_then(|v| v.as_i64()).filter(|&n| n > 0).map(|n| n as usize);
        let labels = diarize::diarize_segments(wav, &keys, &mut emb, n_spk, throttled(emit, "diarize_progress"), cancel)?;
        let tpl = cfg.get("speaker_label").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("Speaker {n}").to_string();
        let assign: Vec<(i64, i64, Option<String>)> =
            keys.iter().zip(&labels).map(|(k, l)| (k.chunk_idx, k.seq, Some(tpl.replace("{n}", &(l + 1).to_string())))).collect();
        j.set_speakers(job_id, &assign)?;
        let mut u = labels.clone();
        u.sort_unstable();
        u.dedup();
        Ok(u.len())
    })();
    match r {
        Ok(found) => {
            emit("log", json!(format!("Falantes identificados: {found} ({:.1}s).", t0.elapsed().as_secs_f64())));
            emit("speakers", json!({"count": found}));
            Ok(())
        }
        Err(e) if is_cancelled(&e) => Err(e),
        Err(e) => {
            log::error!("Falha na diarização: {e:?}");
            let msg = format!("Não foi possível identificar os falantes: {e}");
            j.add_warning(job_id, &msg)?;
            emit("warning", json!(msg));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::default_cpu_threads;

    #[test]
    fn cpu_threads_follow_physical_cores() {
        assert_eq!(default_cpu_threads(16, 32), 16);
        assert_eq!(default_cpu_threads(4, 8), 4);
        assert_eq!(default_cpu_threads(6, 6), 6);
        assert_eq!(default_cpu_threads(64, 128), 16);
        assert_eq!(default_cpu_threads(0, 8), 4);
        assert_eq!(default_cpu_threads(0, 1), 1);
        assert_eq!(default_cpu_threads(1, 1), 1);
    }
}
