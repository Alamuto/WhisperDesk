//! Silero VAD (v6, ONNX) — porte fiel de `faster_whisper.vad`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use once_cell::sync::OnceCell;
use ort::session::Session;
use ort::value::Tensor;
use parking_lot::Mutex;

pub const SR: usize = 16_000;
const WINDOW: usize = 512;
const CONTEXT: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct VadOptions {
    pub threshold: f32,
    pub neg_threshold: Option<f32>,
    pub min_speech_duration_ms: u32,
    pub max_speech_duration_s: f32,
    pub min_silence_duration_ms: u32,
    pub speech_pad_ms: u32,
}

impl Default for VadOptions {
    fn default() -> Self {
        Self {
            threshold: 0.5,
            neg_threshold: None,
            min_speech_duration_ms: 0,
            max_speech_duration_s: f32::INFINITY,
            min_silence_duration_ms: 2000,
            speech_pad_ms: 400,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Speech {
    pub start: usize,
    pub end: usize,
}

fn model_path() -> PathBuf {
    crate::paths::resource_dir().join("assets").join("silero_vad_v6.onnx")
}

static MODEL: OnceCell<Mutex<Session>> = OnceCell::new();

fn model() -> Result<&'static Mutex<Session>> {
    MODEL.get_or_try_init(|| {
        let s = super::ort_session(&model_path(), 1, 1).with_context(|| "VAD: falha ao carregar o modelo".to_string())?;
        Ok(Mutex::new(s))
    })
}

/// Probabilidade de fala por janela de 512 amostras (o áudio deve ser múltiplo de 512).
pub fn speech_probs(audio: &[f32]) -> Result<Vec<f32>> {
    assert!(audio.len() % WINDOW == 0);
    let n = audio.len() / WINDOW;
    if n == 0 {
        return Ok(Vec::new());
    }
    // contexto = últimas 64 amostras da janela anterior (zeros na primeira)
    let row = WINDOW + CONTEXT;
    let mut batched = vec![0f32; n * row];
    for i in 0..n {
        let dst = &mut batched[i * row..(i + 1) * row];
        if i > 0 {
            dst[..CONTEXT].copy_from_slice(&audio[i * WINDOW - CONTEXT..i * WINDOW]);
        }
        dst[CONTEXT..].copy_from_slice(&audio[i * WINDOW..(i + 1) * WINDOW]);
    }
    let mut h = vec![0f32; 128];
    let mut c = vec![0f32; 128];
    let mut out = Vec::with_capacity(n);
    let mut sess = model()?.lock();
    const BATCH: usize = 10_000;
    let mut i = 0;
    while i < n {
        let m = (n - i).min(BATCH);
        let input = Tensor::from_array(([m, row], batched[i * row..(i + m) * row].to_vec()))?;
        let th = Tensor::from_array(([1usize, 1, 128], h.clone()))?;
        let tc = Tensor::from_array(([1usize, 1, 128], c.clone()))?;
        let res = sess.run(ort::inputs!["input" => input, "h" => th, "c" => tc])?;
        let (_, p) = res[0].try_extract_tensor::<f32>()?;
        out.extend_from_slice(&p[..m.min(p.len())]);
        let (_, nh) = res[1].try_extract_tensor::<f32>()?;
        let (_, nc) = res[2].try_extract_tensor::<f32>()?;
        h = nh.to_vec();
        c = nc.to_vec();
        i += m;
    }
    Ok(out)
}

pub fn get_speech_timestamps(audio: &[f32], o: &VadOptions) -> Result<Vec<Speech>> {
    let sr = SR as f64;
    let min_speech_samples = sr * o.min_speech_duration_ms as f64 / 1000.0;
    let pad = sr * o.speech_pad_ms as f64 / 1000.0;
    let max_speech_samples = sr * o.max_speech_duration_s as f64 - WINDOW as f64 - 2.0 * pad;
    let min_silence_samples = sr * o.min_silence_duration_ms as f64 / 1000.0;
    let min_silence_at_max = sr * 98.0 / 1000.0;
    let len = audio.len();

    let mut padded = audio.to_vec();
    padded.resize(len + (WINDOW - len % WINDOW), 0.0);
    let probs = speech_probs(&padded)?;

    let threshold = o.threshold;
    let neg = o.neg_threshold.unwrap_or((threshold - 0.15).max(0.01));
    let mut triggered = false;
    let mut speeches: Vec<(usize, usize)> = Vec::new();
    let mut cur_start: Option<usize> = None;
    let (mut temp_end, mut prev_end, mut next_start) = (0usize, 0usize, 0usize);

    for (i, &p) in probs.iter().enumerate() {
        let pos = WINDOW * i;
        if p >= threshold && temp_end != 0 {
            temp_end = 0;
            if next_start < prev_end {
                next_start = pos;
            }
        }
        if p >= threshold && !triggered {
            triggered = true;
            cur_start = Some(pos);
            continue;
        }
        if triggered && (pos as f64 - cur_start.unwrap_or(0) as f64) > max_speech_samples {
            if prev_end != 0 {
                speeches.push((cur_start.unwrap_or(0), prev_end));
                cur_start = None;
                if next_start < prev_end {
                    triggered = false;
                } else {
                    cur_start = Some(next_start);
                }
                prev_end = 0;
                next_start = 0;
                temp_end = 0;
            } else {
                speeches.push((cur_start.unwrap_or(0), pos));
                cur_start = None;
                prev_end = 0;
                next_start = 0;
                temp_end = 0;
                triggered = false;
                continue;
            }
        }
        if p < neg && triggered {
            if temp_end == 0 {
                temp_end = pos;
            }
            if (pos - temp_end) as f64 > min_silence_at_max {
                prev_end = temp_end;
            }
            if ((pos - temp_end) as f64) < min_silence_samples {
                continue;
            }
            let s = cur_start.unwrap_or(0);
            if (temp_end as f64 - s as f64) > min_speech_samples {
                speeches.push((s, temp_end));
            }
            cur_start = None;
            prev_end = 0;
            next_start = 0;
            temp_end = 0;
            triggered = false;
            continue;
        }
    }
    if let Some(s) = cur_start {
        if (len as f64 - s as f64) > min_speech_samples {
            speeches.push((s, len));
        }
    }

    let padi = pad as i64;
    let n = speeches.len();
    let mut sp: Vec<(i64, i64)> = speeches.into_iter().map(|(a, b)| (a as i64, b as i64)).collect();
    for i in 0..n {
        if i == 0 {
            sp[0].0 = (sp[0].0 - padi).max(0);
        }
        if i != n - 1 {
            let silence = sp[i + 1].0 - sp[i].1;
            if (silence as f64) < 2.0 * pad {
                sp[i].1 += silence / 2;
                sp[i + 1].0 = (sp[i + 1].0 - silence / 2).max(0);
            } else {
                sp[i].1 = (sp[i].1 + padi).min(len as i64);
                sp[i + 1].0 = (sp[i + 1].0 - padi).max(0);
            }
        } else {
            sp[i].1 = (sp[i].1 + padi).min(len as i64);
        }
    }
    Ok(sp.into_iter().map(|(a, b)| Speech { start: a as usize, end: b as usize }).collect())
}

/// Mapeia tempos do áudio concatenado (só fala) de volta para o original.
pub struct SpeechTimestampsMap {
    chunk_end_sample: Vec<usize>,
    total_silence_before: Vec<f64>,
}

impl SpeechTimestampsMap {
    pub fn new(chunks: &[Speech]) -> Self {
        let mut prev_end = 0usize;
        let mut silent = 0usize;
        let mut ce = Vec::new();
        let mut ts = Vec::new();
        for c in chunks {
            silent += c.start.saturating_sub(prev_end);
            prev_end = c.end;
            ce.push(c.end - silent);
            ts.push(silent as f64 / SR as f64);
        }
        Self { chunk_end_sample: ce, total_silence_before: ts }
    }

    pub fn chunk_index(&self, time: f64, is_end: bool) -> usize {
        let sample = (time * SR as f64) as usize;
        if is_end {
            if let Some(i) = self.chunk_end_sample.iter().position(|&x| x == sample) {
                return i;
            }
        }
        let idx = self.chunk_end_sample.partition_point(|&x| x <= sample);
        idx.min(self.chunk_end_sample.len().saturating_sub(1))
    }

    pub fn original_time(&self, time: f64, chunk_index: Option<usize>, is_end: bool) -> f64 {
        if self.chunk_end_sample.is_empty() {
            return time;
        }
        let ci = chunk_index.unwrap_or_else(|| self.chunk_index(time, is_end));
        ((self.total_silence_before[ci] + time) * 100.0).round() / 100.0
    }
}

/// Concatena os trechos de fala (sem limite de duração, como o modo sequencial do faster-whisper).
pub fn collect_chunks(audio: &[f32], chunks: &[Speech]) -> Vec<f32> {
    let mut out = Vec::new();
    for c in chunks {
        out.extend_from_slice(&audio[c.start.min(audio.len())..c.end.min(audio.len())]);
    }
    out
}
