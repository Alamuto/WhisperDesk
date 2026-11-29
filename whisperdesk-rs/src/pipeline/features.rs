//! Log-Mel do Whisper — porte fiel de `faster_whisper.feature_extractor`.

use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::FftPlanner;

pub const SAMPLING_RATE: usize = 16_000;
pub const HOP_LENGTH: usize = 160;
pub const N_FFT: usize = 400;
pub const CHUNK_LENGTH: usize = 30;
pub const N_SAMPLES: usize = CHUNK_LENGTH * SAMPLING_RATE;
pub const NB_MAX_FRAMES: usize = N_SAMPLES / HOP_LENGTH;
pub const TIME_PER_FRAME: f64 = HOP_LENGTH as f64 / SAMPLING_RATE as f64;

/// Espectrograma [n_mels][n_frames] (linha = banda mel).
#[derive(Clone, Debug)]
pub struct Mel {
    pub n_mels: usize,
    pub n_frames: usize,
    pub data: Vec<f32>,
}

impl Mel {
    pub fn at(&self, m: usize, f: usize) -> f32 {
        self.data[m * self.n_frames + f]
    }

    /// Recorte [start, end) de quadros, completado com zeros até `width` (pad_or_trim).
    pub fn window(&self, start: usize, end: usize, width: usize) -> Vec<f32> {
        let mut out = vec![0f32; self.n_mels * width];
        let end = end.min(self.n_frames);
        let n = end.saturating_sub(start).min(width);
        for m in 0..self.n_mels {
            let src = &self.data[m * self.n_frames + start..m * self.n_frames + start + n];
            out[m * width..m * width + n].copy_from_slice(src);
        }
        out
    }
}

pub struct FeatureExtractor {
    pub n_mels: usize,
    filters: Vec<f32>, // [n_mels][n_fft/2+1]
    window: Vec<f32>,
    fft: Arc<dyn rustfft::Fft<f32>>,
}

fn mel_filters(sr: usize, n_fft: usize, n_mels: usize) -> Vec<f32> {
    let n_freq = n_fft / 2 + 1;
    let fftfreqs: Vec<f64> = (0..n_freq).map(|i| i as f64 * sr as f64 / n_fft as f64).collect();
    let min_mel = 0.0;
    let max_mel = 45.245640471924965;
    let mels: Vec<f64> = (0..n_mels + 2).map(|i| min_mel + (max_mel - min_mel) * i as f64 / (n_mels + 1) as f64).collect();
    let f_sp = 200.0 / 3.0;
    let min_log_hz = 1000.0;
    let min_log_mel = min_log_hz / f_sp;
    let logstep = (6.4f64).ln() / 27.0;
    let freqs: Vec<f64> = mels
        .iter()
        .map(|&m| if m >= min_log_mel { min_log_hz * (logstep * (m - min_log_mel)).exp() } else { f_sp * m })
        .collect();
    let fdiff: Vec<f64> = freqs.windows(2).map(|w| w[1] - w[0]).collect();
    let mut w = vec![0f32; n_mels * n_freq];
    for m in 0..n_mels {
        let enorm = 2.0 / (freqs[m + 2] - freqs[m]);
        for (k, &ff) in fftfreqs.iter().enumerate() {
            let lower = -(freqs[m] - ff) / fdiff[m];
            let upper = (freqs[m + 2] - ff) / fdiff[m + 1];
            let v = lower.min(upper).max(0.0);
            w[m * n_freq + k] = (v * enorm) as f32;
        }
    }
    w
}

impl FeatureExtractor {
    pub fn new(n_mels: usize) -> Self {
        let window: Vec<f32> = (0..N_FFT)
            .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / N_FFT as f64).cos()) as f32)
            .collect();
        let fft = FftPlanner::<f32>::new().plan_fft_forward(N_FFT);
        Self { n_mels, filters: mel_filters(SAMPLING_RATE, N_FFT, n_mels), window, fft }
    }

    /// `padding` amostras de zeros no fim (160 no faster-whisper; N_SAMPLES no modo sequencial).
    pub fn compute(&self, waveform: &[f32], padding: usize) -> Mel {
        let mut wav = Vec::with_capacity(waveform.len() + padding);
        wav.extend_from_slice(waveform);
        wav.resize(waveform.len() + padding, 0.0);
        // center=True, reflect
        let pad = N_FFT / 2;
        let len = wav.len();
        let mut x = Vec::with_capacity(len + 2 * pad);
        for i in (1..=pad).rev() {
            x.push(if len > i { wav[i] } else { 0.0 });
        }
        x.extend_from_slice(&wav);
        for i in 0..pad {
            let j = len as isize - 2 - i as isize;
            x.push(if j >= 0 { wav[j as usize] } else { 0.0 });
        }
        let n_frames_full = 1 + (x.len() - N_FFT) / HOP_LENGTH;
        let n_frames = n_frames_full.saturating_sub(1); // descarta o último quadro (stft[..., :-1])
        let n_freq = N_FFT / 2 + 1;
        let n_mels = self.n_mels;
        let mut data = vec![0f32; n_mels * n_frames];

        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16);
        let per = n_frames.div_ceil(threads.max(1)).max(1);
        let mut cols: Vec<Vec<f32>> = Vec::new();
        std::thread::scope(|s| {
            let mut hs = Vec::new();
            for t in 0..threads {
                let a = t * per;
                let b = ((t + 1) * per).min(n_frames);
                if a >= b {
                    break;
                }
                let x = &x;
                let fft = self.fft.clone();
                let window = &self.window;
                let filters = &self.filters;
                hs.push(s.spawn(move || {
                    let mut out = vec![0f32; (b - a) * n_mels];
                    let mut buf = vec![Complex32::new(0.0, 0.0); N_FFT];
                    let mut scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
                    let mut mag = vec![0f32; n_freq];
                    for f in a..b {
                        let off = f * HOP_LENGTH;
                        for i in 0..N_FFT {
                            buf[i] = Complex32::new(x[off + i] * window[i], 0.0);
                        }
                        fft.process_with_scratch(&mut buf, &mut scratch);
                        for k in 0..n_freq {
                            mag[k] = buf[k].norm_sqr();
                        }
                        for m in 0..n_mels {
                            let row = &filters[m * n_freq..(m + 1) * n_freq];
                            let mut acc = 0f32;
                            for k in 0..n_freq {
                                acc += row[k] * mag[k];
                            }
                            out[(f - a) * n_mels + m] = acc.max(1e-10).log10();
                        }
                    }
                    (a, out)
                }));
            }
            for h in hs {
                let (a, out) = h.join().unwrap();
                let _ = a;
                cols.push(out);
            }
        });
        let mut f0 = 0;
        let mut max = f32::NEG_INFINITY;
        for c in &cols {
            let nf = c.len() / n_mels;
            for f in 0..nf {
                for m in 0..n_mels {
                    let v = c[f * n_mels + m];
                    data[m * n_frames + f0 + f] = v;
                    if v > max {
                        max = v;
                    }
                }
            }
            f0 += nf;
        }
        let floor = max - 8.0;
        for v in data.iter_mut() {
            *v = (v.max(floor) + 4.0) / 4.0;
        }
        Mel { n_mels, n_frames, data }
    }
}
