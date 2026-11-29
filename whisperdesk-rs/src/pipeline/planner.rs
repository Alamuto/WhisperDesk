//! Planejamento de chunks: cortes no meio de silêncios reais (VAD), nunca no meio de fonemas.

use std::path::Path;

use anyhow::{bail, Result};

use super::vad::{get_speech_timestamps, VadOptions};

pub const SR: i64 = 16_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkPlan {
    pub idx: i64,
    /// amostra inicial de posse (inclusiva)
    pub start: i64,
    /// amostra final de posse (exclusiva)
    pub end: i64,
    pub pad_left: i64,
    pub pad_right: i64,
    pub forced: bool,
}

/// Lê [start, stop) do WAV de trabalho (mono 16 kHz s16) como f32.
pub fn read_wav(wav_path: &Path, start: i64, stop: i64) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(wav_path)?;
    let spec = r.spec();
    if spec.sample_rate as i64 != SR {
        bail!("WAV de trabalho com sample rate inesperado: {}", spec.sample_rate);
    }
    let ch = spec.channels.max(1) as usize;
    let total = r.duration() as i64;
    let start = start.clamp(0, total);
    let stop = stop.clamp(start, total);
    r.seek(start as u32)?;
    let n = ((stop - start) as usize) * ch;
    let mut out = Vec::with_capacity((stop - start) as usize);
    match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32;
            let mut acc = 0f32;
            for (i, s) in r.samples::<i32>().take(n).enumerate() {
                acc += s? as f32 * scale;
                if (i + 1) % ch == 0 {
                    out.push(acc / ch as f32);
                    acc = 0.0;
                }
            }
        }
        hound::SampleFormat::Float => {
            let mut acc = 0f32;
            for (i, s) in r.samples::<f32>().take(n).enumerate() {
                acc += s?;
                if (i + 1) % ch == 0 {
                    out.push(acc / ch as f32);
                    acc = 0.0;
                }
            }
        }
    }
    Ok(out)
}

fn gaps(audio: &[f32]) -> Result<Vec<(usize, usize)>> {
    let speech = get_speech_timestamps(
        audio,
        &VadOptions { threshold: 0.5, min_silence_duration_ms: 150, speech_pad_ms: 30, ..Default::default() },
    )?;
    let mut out = Vec::new();
    let mut cursor = 0;
    for s in speech {
        if s.start > cursor {
            out.push((cursor, s.start));
        }
        cursor = cursor.max(s.end);
    }
    if cursor < audio.len() {
        out.push((cursor, audio.len()));
    }
    Ok(out)
}

/// Retorna (offset_de_corte_na_janela, forçado?).
pub fn best_cut(audio: &[f32], min_gap: usize) -> Result<(usize, bool)> {
    let g = gaps(audio)?;
    // max() do Python devolve o PRIMEIRO máximo
    let mut best: Option<(usize, usize)> = None;
    for &(a, b) in &g {
        if best.map(|(x, y)| b - a > y - x).unwrap_or(true) {
            best = Some((a, b));
        }
    }
    if let Some((g0, g1)) = best {
        if g1 - g0 >= min_gap {
            return Ok(((g0 + g1) / 2, false));
        }
    }
    // Sem silêncio utilizável: quadro de 20 ms com menor energia.
    let frame = (SR / 50) as usize;
    let n = audio.len() / frame;
    if n == 0 {
        return Ok((audio.len(), true));
    }
    let mut k = 0;
    let mut kmin = f64::INFINITY;
    for i in 0..n {
        let e: f64 = audio[i * frame..(i + 1) * frame].iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>() / frame as f64;
        let rms = e.sqrt();
        if rms < kmin {
            kmin = rms;
            k = i;
        }
    }
    Ok((k * frame + frame / 2, true))
}

pub fn plan_chunks(
    wav_path: &Path,
    total_samples: i64,
    target_s: i64,
    search_s: i64,
    min_gap_ms: i64,
    forced_pad_s: f64,
    mut on_progress: impl FnMut(f64),
) -> Result<Vec<ChunkPlan>> {
    let (target, search) = (target_s * SR, search_s * SR);
    let min_gap = (min_gap_ms * SR / 1000) as usize;
    let pad = (forced_pad_s * SR as f64) as i64;

    let mut cuts: Vec<(i64, bool)> = vec![(0, false)];
    let mut pos = 0;
    while total_samples - pos > target + search {
        let win_start = pos + target - search;
        let (off, forced) = best_cut(&read_wav(wav_path, win_start, pos + target)?, min_gap)?;
        let cut = win_start + off as i64;
        cuts.push((cut, forced));
        pos = cut;
        on_progress((pos as f64 / total_samples as f64).min(1.0));
    }
    cuts.push((total_samples, false));

    let mut plans = Vec::new();
    for i in 0..cuts.len() - 1 {
        let ((a, fa), (b, fb)) = (cuts[i], cuts[i + 1]);
        plans.push(ChunkPlan {
            idx: i as i64,
            start: a,
            end: b,
            pad_left: if fa { pad.min(a) } else { 0 },
            pad_right: if fb { pad.min(total_samples - b) } else { 0 },
            forced: fa || fb,
        });
    }
    Ok(plans)
}

/// Parâmetros padrão do worker.
pub fn plan_default(wav_path: &Path, total_samples: i64, on_progress: impl FnMut(f64)) -> Result<Vec<ChunkPlan>> {
    plan_chunks(wav_path, total_samples, 600, 60, 300, 2.0, on_progress)
}
