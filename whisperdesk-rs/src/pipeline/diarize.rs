//! Diarização ("quem falou o quê") 100% local — porte de `app/pipeline/diarize.py`.
//!
//! fbank Kaldi (80 bandas) → embedding WeSpeaker ResNet34 (ONNX) → agrupamento aglomerativo
//! (ligação média, cosseno) ou k-means esférico ponderado quando o número de falantes é fixo.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{anyhow, bail, Result};
use once_cell::sync::Lazy;
use ort::session::Session;
use ort::value::Tensor;
use rustfft::num_complex::Complex64;
use rustfft::FftPlanner;

use super::journal::SegmentKeyRow;

pub const SR: i64 = 16_000;
pub const SPK_REPO: &str = "Wespeaker/wespeaker-voxceleb-resnet34";
pub const SPK_FILE: &str = "voxceleb_resnet34.onnx";
pub const SPK_DIR: &str = "speaker-resnet34";
pub const SPK_DOWNLOAD_MB: u64 = 26;

const MIN_EMBED_S: f64 = 0.9;
const MAX_EMBED_S: f64 = 12.0;
pub const AUTO_THRESHOLD: f64 = 0.62;
const MAX_CLUSTER_ITEMS: usize = 1000;

const N_FFT: usize = 512;
const WIN: usize = 400;
const HOP: usize = 160;
const N_MELS: usize = 80;

static MEL_BANKS: Lazy<Vec<f64>> = Lazy::new(|| {
    let mel = |f: f64| 1127.0 * (1.0 + f / 700.0).ln();
    let (low, high) = (20.0, SR as f64 / 2.0);
    let (mlow, mhigh) = (mel(low), mel(high));
    let delta = (mhigh - mlow) / (N_MELS + 1) as f64;
    let n_bins = N_FFT / 2;
    let w = n_bins + 1;
    let mut banks = vec![0f64; N_MELS * w];
    for b in 0..N_MELS {
        let (left, center, right) = (mlow + b as f64 * delta, mlow + (b + 1) as f64 * delta, mlow + (b + 2) as f64 * delta);
        for k in 0..n_bins {
            let mf = mel(k as f64 * SR as f64 / N_FFT as f64);
            let up = (mf - left) / (center - left);
            let down = (right - mf) / (right - center);
            // float32 como no numpy
            banks[b * w + k] = (up.min(down).max(0.0) as f32) as f64;
        }
    }
    banks
});

static POVEY: Lazy<Vec<f64>> = Lazy::new(|| {
    (0..WIN)
        .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (WIN - 1) as f64).cos()).powf(0.85))
        .collect()
});

/// Fbank log-mel compatível com torchaudio.compliance.kaldi.fbank (dither=0, povey) + CMN.
/// Retorna [n_frames][80].
pub fn fbank(audio: &[f32]) -> (usize, Vec<f32>) {
    let mut x: Vec<f32> = audio.iter().map(|v| v * 32768.0).collect();
    if x.len() < WIN {
        x.resize(WIN, 0.0);
    }
    let n = 1 + (x.len() - WIN) / HOP;
    let fft = FftPlanner::<f64>::new().plan_fft_forward(N_FFT);
    let banks = &*MEL_BANKS;
    let w = N_FFT / 2 + 1;
    let eps = f32::EPSILON as f64;
    let mut feats = vec![0f64; n * N_MELS];
    let mut buf = vec![Complex64::new(0.0, 0.0); N_FFT];
    let mut frame = vec![0f64; WIN];
    for f in 0..n {
        let off = f * HOP;
        for i in 0..WIN {
            frame[i] = x[off + i] as f64;
        }
        let mean = frame.iter().sum::<f64>() / WIN as f64;
        for v in frame.iter_mut() {
            *v -= mean;
        }
        // pré-ênfase: x[i] - 0.97*x[i-1] (x[-1] = x[0])
        let mut prev = frame[0];
        for i in 0..WIN {
            let cur = frame[i];
            frame[i] = cur - 0.97 * prev;
            prev = cur;
        }
        for i in 0..N_FFT {
            buf[i] = Complex64::new(if i < WIN { frame[i] * POVEY[i] } else { 0.0 }, 0.0);
        }
        fft.process(&mut buf);
        for m in 0..N_MELS {
            let mut acc = 0.0;
            for k in 0..w {
                acc += buf[k].norm_sqr() * banks[m * w + k];
            }
            feats[f * N_MELS + m] = acc.max(eps).ln();
        }
    }
    for m in 0..N_MELS {
        let mean = (0..n).map(|f| feats[f * N_MELS + m]).sum::<f64>() / n as f64;
        for f in 0..n {
            feats[f * N_MELS + m] -= mean;
        }
    }
    (n, feats.into_iter().map(|v| v as f32).collect())
}

// ----------------------------------------------------------------------------- modelo
pub fn model_path(models_root: &Path) -> PathBuf {
    models_root.join(SPK_DIR).join(SPK_FILE)
}

pub fn is_model_ready(models_root: &Path) -> bool {
    let p = model_path(models_root);
    p.is_file() && p.parent().map(|d| d.join(".complete").is_file()).unwrap_or(false)
}

pub fn ensure_model(models_root: &Path, mut on_progress: impl FnMut(u64, u64), cancel: Option<&AtomicBool>) -> Result<PathBuf> {
    if is_model_ready(models_root) {
        return Ok(model_path(models_root));
    }
    let target = models_root.join(SPK_DIR);
    std::fs::create_dir_all(&target)?;
    let expected = SPK_DOWNLOAD_MB << 20;
    let dst = model_path(models_root);
    let part = target.join(format!("{SPK_FILE}.incomplete"));
    let res: Result<()> = (|| {
        let ag = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(20))
            .timeout_read(std::time::Duration::from_secs(60))
            .user_agent("WhisperDesk")
            .build();
        let url = format!("https://huggingface.co/{SPK_REPO}/resolve/main/{SPK_FILE}");
        let resp = ag.get(&url).call()?;
        let mut f = std::fs::File::create(&part)?;
        let mut rd = resp.into_reader();
        let mut buf = vec![0u8; 1 << 16];
        let mut got = 0u64;
        let mut last = Instant::now();
        loop {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                bail!("download cancelado");
            }
            let n = rd.read(&mut buf)?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n])?;
            got += n as u64;
            if last.elapsed().as_millis() >= 400 {
                last = Instant::now();
                on_progress(got.min(expected), expected);
            }
        }
        f.flush()?;
        drop(f);
        std::fs::rename(&part, &dst)?;
        Ok(())
    })();
    if let Err(e) = res {
        if e.to_string().contains("cancelado") {
            return Err(e);
        }
        return Err(anyhow!(
            "Falha ao baixar o modelo de falantes. Verifique a conexão com huggingface.co. Detalhe: {e}"
        ));
    }
    std::fs::write(target.join(".complete"), chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string())?;
    on_progress(expected, expected);
    Ok(dst)
}

pub struct SpeakerEmbedder {
    sess: Session,
    input: String,
}

impl SpeakerEmbedder {
    pub fn new(onnx: &Path) -> Result<Self> {
        let threads = num_cpus::get().saturating_sub(2).max(1);
        let sess = super::ort_session(onnx, 1, threads)?;
        let input = sess.inputs().first().map(|i| i.name().to_string()).unwrap_or_else(|| "feats".into());
        Ok(Self { sess, input })
    }

    pub fn embed(&mut self, audio: &[f32]) -> Result<Vec<f32>> {
        let (n, feats) = fbank(audio);
        let t = Tensor::from_array(([1usize, n, N_MELS], feats))?;
        let res = self.sess.run(ort::inputs![self.input.as_str() => t])?;
        let (_, e) = res[0].try_extract_tensor::<f32>()?;
        let norm = e.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>().sqrt() + 1e-9;
        Ok(e.iter().map(|v| (*v as f64 / norm) as f32).collect())
    }
}

// ----------------------------------------------------------------------------- agrupamento
type Mat = Vec<Vec<f64>>;

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn normalize(v: &mut [f64]) {
    let n = dot(v, v).sqrt() + 1e-9;
    for x in v.iter_mut() {
        *x /= n;
    }
}

fn renumber(labels: &[usize]) -> Vec<usize> {
    let mut order: HashMap<usize, usize> = HashMap::new();
    for &l in labels {
        let k = order.len();
        order.entry(l).or_insert(k);
    }
    labels.iter().map(|l| order[l]).collect()
}

/// Aglomerativo com ligação média sobre distância de cosseno.
pub fn cluster(emb: &Mat, num_speakers: Option<usize>, threshold: f64) -> Vec<usize> {
    let n = emb.len();
    if n <= 1 {
        return vec![0; n];
    }
    let mut dist = vec![vec![0f64; n]; n];
    for i in 0..n {
        for j in 0..n {
            dist[i][j] = if i == j { f64::INFINITY } else { 1.0 - dot(&emb[i], &emb[j]) };
        }
    }
    let mut members: BTreeMap<usize, Vec<usize>> = (0..n).map(|i| (i, vec![i])).collect();
    let mut size = vec![1f64; n];
    let mut active = vec![true; n];
    let target = num_speakers.map(|k| k.max(1)).unwrap_or(1);
    while active.iter().filter(|&&a| a).count() > target {
        let sub: Vec<usize> = (0..n).filter(|&i| active[i]).collect();
        let (mut a, mut b, mut dmin) = (sub[0], sub[0], f64::INFINITY);
        for &r in &sub {
            for &c in &sub {
                if dist[r][c] < dmin {
                    dmin = dist[r][c];
                    a = r;
                    b = c;
                }
            }
        }
        if dmin == f64::INFINITY {
            // np.argmin de tudo-inf devolve o primeiro elemento (a == b): nada a unir
            break;
        }
        if num_speakers.is_none() && dmin > threshold {
            break;
        }
        let (na, nb) = (size[a], size[b]);
        let newd: Vec<f64> = (0..n).map(|c| (na * dist[a][c] + nb * dist[b][c]) / (na + nb)).collect();
        for c in 0..n {
            dist[a][c] = newd[c];
            dist[c][a] = newd[c];
        }
        dist[a][a] = f64::INFINITY;
        for c in 0..n {
            dist[b][c] = f64::INFINITY;
            dist[c][b] = f64::INFINITY;
        }
        size[a] = na + nb;
        active[b] = false;
        let mb = members.remove(&b).unwrap_or_default();
        members.entry(a).or_default().extend(mb);
    }
    // a ordem de dict do Python é de inserção (0..n), igual à BTreeMap aqui
    let mut labels = vec![0usize; n];
    for (lab, idxs) in members.values().enumerate() {
        for &i in idxs {
            labels[i] = lab;
        }
    }
    renumber(&labels)
}

fn weighted_cost(emb: &Mat, labels: &[usize], w: &[f64]) -> f64 {
    let mut cost = 0.0;
    let mut labs: Vec<usize> = labels.to_vec();
    labs.sort_unstable();
    labs.dedup();
    let d = emb[0].len();
    for c in labs {
        let mut cen = vec![0f64; d];
        for (i, e) in emb.iter().enumerate() {
            if labels[i] == c {
                for k in 0..d {
                    cen[k] += e[k] * w[i];
                }
            }
        }
        normalize(&mut cen);
        for (i, e) in emb.iter().enumerate() {
            if labels[i] == c {
                cost += w[i] * (1.0 - dot(e, &cen));
            }
        }
    }
    cost
}

/// Gerador determinístico simples (o numpy usa PCG64; aqui basta reprodutibilidade).
struct Rng(u64);
impl Rng {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }
    fn choice(&mut self, p: &[f64]) -> usize {
        let r = self.next_f64() * p.iter().sum::<f64>();
        let mut acc = 0.0;
        for (i, &v) in p.iter().enumerate() {
            acc += v;
            if r < acc {
                return i;
            }
        }
        p.len() - 1
    }
    fn integers(&mut self, n: usize) -> usize {
        ((self.next_f64() * n as f64) as usize).min(n - 1)
    }
}

fn argmax_rows(emb: &Mat, cents: &Mat) -> Vec<usize> {
    emb.iter()
        .map(|e| {
            let mut best = 0;
            let mut bv = f64::NEG_INFINITY;
            for (c, cen) in cents.iter().enumerate() {
                let v = dot(e, cen);
                if v > bv {
                    bv = v;
                    best = c;
                }
            }
            best
        })
        .collect()
}

/// Número fixo de falantes: k-means esférico ponderado pela duração vs. aglomerativo; fica o menor custo.
pub fn cluster_fixed(emb: &Mat, k: usize, weights: &[f64], restarts: usize, seed: u64) -> Vec<usize> {
    let n = emb.len();
    let k = k.max(1).min(n);
    let total: f64 = weights.iter().sum();
    let w: Vec<f64> = weights.iter().map(|v| v / if total == 0.0 { 1.0 } else { total }).collect();
    let mut cands = vec![cluster(emb, Some(k), AUTO_THRESHOLD)];
    let mut rng = Rng(seed);
    for _ in 0..restarts {
        let mut cents: Mat = vec![emb[rng.choice(&w)].clone()];
        for _ in 1..k {
            let d: Vec<f64> = emb
                .iter()
                .enumerate()
                .map(|(i, e)| cents.iter().map(|c| 1.0 - dot(e, c)).fold(f64::INFINITY, f64::min).max(0.0) * w[i])
                .collect();
            let s: f64 = d.iter().sum();
            cents.push(if s > 0.0 { emb[rng.choice(&d)].clone() } else { emb[rng.integers(n)].clone() });
        }
        let mut lab = argmax_rows(emb, &cents);
        for _ in 0..30 {
            let mut c2 = Vec::new();
            for c in 0..k {
                let mut v = vec![0f64; emb[0].len()];
                let mut any = false;
                for (i, e) in emb.iter().enumerate() {
                    if lab[i] == c {
                        any = true;
                        for t in 0..v.len() {
                            v[t] += e[t] * w[i];
                        }
                    }
                }
                if !any {
                    v = cents[c].clone();
                }
                normalize(&mut v);
                c2.push(v);
            }
            cents = c2;
            let new = argmax_rows(emb, &cents);
            if new == lab {
                break;
            }
            lab = new;
        }
        cands.push(lab);
    }
    let mut best = 0;
    let mut bc = f64::INFINITY;
    for (i, c) in cands.iter().enumerate() {
        let v = weighted_cost(emb, c, &w);
        if v < bc {
            bc = v;
            best = i;
        }
    }
    renumber(&cands[best])
}

fn merge_tiny_clusters(emb: &Mat, labels: &[usize], durations: &[f64], min_share: f64) -> Vec<usize> {
    let total = {
        let t: f64 = durations.iter().sum();
        if t == 0.0 { 1.0 } else { t }
    };
    let mut labs: Vec<usize> = labels.to_vec();
    labs.sort_unstable();
    labs.dedup();
    if labs.len() <= 1 {
        return labels.to_vec();
    }
    let d = emb[0].len();
    let mut cents: HashMap<usize, Vec<f64>> = HashMap::new();
    let mut share: HashMap<usize, f64> = HashMap::new();
    for &l in &labs {
        let mut c = vec![0f64; d];
        let mut cnt = 0.0;
        let mut s = 0.0;
        for (i, e) in emb.iter().enumerate() {
            if labels[i] == l {
                cnt += 1.0;
                s += durations[i];
                for t in 0..d {
                    c[t] += e[t];
                }
            }
        }
        for v in c.iter_mut() {
            *v /= cnt;
        }
        cents.insert(l, c);
        share.insert(l, s / total);
    }
    let big: Vec<usize> = labs.iter().copied().filter(|l| share[l] >= min_share).collect();
    if big.is_empty() {
        return labels.to_vec();
    }
    let mut out = labels.to_vec();
    for &l in &labs {
        if big.contains(&l) {
            continue;
        }
        let mut c = cents[&l].clone();
        normalize(&mut c);
        let mut best = big[0];
        let mut bv = f64::NEG_INFINITY;
        for &b in &big {
            let mut cb = cents[&b].clone();
            normalize(&mut cb);
            let v = dot(&c, &cb);
            if v > bv {
                bv = v;
                best = b;
            }
        }
        for (i, x) in labels.iter().enumerate() {
            if *x == l {
                out[i] = best;
            }
        }
    }
    renumber(&out)
}

/// Índice do falante (0..k-1) de cada segmento, na mesma ordem de `segments`.
pub fn diarize_segments(
    wav_path: &Path,
    segments: &[SegmentKeyRow],
    embedder: &mut SpeakerEmbedder,
    num_speakers: Option<usize>,
    mut on_progress: impl FnMut(f64),
    cancel: &AtomicBool,
) -> Result<Vec<usize>> {
    let n = segments.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut reader = hound::WavReader::open(wav_path)?;
    let total = reader.duration() as i64;
    let channels = reader.spec().channels as usize;
    let mut usable = Vec::new();
    let mut embs: Mat = Vec::new();
    let mut durs = Vec::new();
    let mut last = Instant::now() - std::time::Duration::from_secs(1);
    for (i, s) in segments.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            bail!(super::CANCELLED);
        }
        let mut a = s.start_ms * SR / 1000;
        let mut b = total.min(s.end_ms * SR / 1000);
        let dur = (b - a) as f64 / SR as f64;
        if dur >= MIN_EMBED_S {
            if dur > MAX_EMBED_S {
                let mid = (a + b) / 2;
                let half = (MAX_EMBED_S * SR as f64 / 2.0) as i64;
                a = mid - half;
                b = mid + half;
            }
            let start = a.max(0);
            let len = (b - a).max(0);
            reader.seek(start as u32)?;
            let mut audio = Vec::with_capacity(len as usize);
            let mut samples = reader.samples::<i16>();
            'outer: for _ in 0..len {
                let mut acc = 0f32;
                for _ in 0..channels {
                    match samples.next() {
                        Some(Ok(v)) => acc += v as f32 / 32768.0,
                        _ => break 'outer,
                    }
                }
                audio.push(acc / channels as f32);
            }
            let peak = audio.iter().fold(0f32, |m, v| m.max(v.abs()));
            if audio.len() >= (MIN_EMBED_S * SR as f64) as usize && peak > 1e-4 {
                let e = embedder.embed(&audio)?;
                embs.push(e.into_iter().map(|v| v as f64).collect());
                usable.push(i);
                durs.push(dur);
            }
        }
        if last.elapsed().as_secs_f64() > 0.3 || i == n - 1 {
            last = Instant::now();
            on_progress((i + 1) as f64 / n as f64 * 0.9);
        }
    }
    if usable.is_empty() {
        return Ok(vec![0; n]);
    }
    let labels: Vec<usize> = if usable.len() > MAX_CLUSTER_ITEMS {
        let mut idx: Vec<usize> = (0..durs.len()).collect();
        idx.sort_by(|&x, &y| durs[y].partial_cmp(&durs[x]).unwrap_or(std::cmp::Ordering::Equal));
        let pick: Vec<usize> = idx.into_iter().take(MAX_CLUSTER_ITEMS).collect();
        let ep: Mat = pick.iter().map(|&i| embs[i].clone()).collect();
        let dp: Vec<f64> = pick.iter().map(|&i| durs[i]).collect();
        let lab_s = match num_speakers {
            Some(k) => cluster_fixed(&ep, k, &dp, 12, 7),
            None => merge_tiny_clusters(&ep, &cluster(&ep, None, AUTO_THRESHOLD), &dp, 0.04),
        };
        let k = lab_s.iter().max().copied().unwrap_or(0) + 1;
        let d = embs[0].len();
        let mut cents: Mat = Vec::new();
        for c in 0..k {
            let mut v = vec![0f64; d];
            let mut cnt = 0.0f64;
            for (j, e) in ep.iter().enumerate() {
                if lab_s[j] == c {
                    cnt += 1.0;
                    for t in 0..d {
                        v[t] += e[t];
                    }
                }
            }
            for x in v.iter_mut() {
                *x /= cnt.max(1.0);
            }
            normalize(&mut v);
            cents.push(v);
        }
        argmax_rows(&embs, &cents)
    } else {
        match num_speakers {
            Some(k) => cluster_fixed(&embs, k, &durs, 12, 7),
            None => merge_tiny_clusters(&embs, &cluster(&embs, None, AUTO_THRESHOLD), &durs, 0.04),
        }
    };
    let mut all: Vec<i64> = vec![-1; n];
    for (i, lab) in usable.iter().zip(labels) {
        all[*i] = lab as i64;
    }
    let known: Vec<usize> = (0..n).filter(|&i| all[i] >= 0).collect();
    let midf = |k: usize| (segments[k].start_ms + segments[k].end_ms) as f64 / 2.0;
    for i in 0..n {
        if all[i] >= 0 {
            continue;
        }
        let mid = midf(i);
        let mut best = known[0];
        for &k in &known {
            if (midf(k) - mid).abs() < (midf(best) - mid).abs() {
                best = k;
            }
        }
        all[i] = all[best];
    }
    let mut by_time: Vec<usize> = (0..n).collect();
    by_time.sort_by_key(|&k| segments[k].start_ms);
    let mut order: HashMap<i64, usize> = HashMap::new();
    for idx in by_time {
        let k = order.len();
        order.entry(all[idx]).or_insert(k);
    }
    on_progress(1.0);
    Ok(all.iter().map(|l| order[l]).collect())
}
