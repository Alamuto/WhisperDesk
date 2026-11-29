//! Porte fiel do decodificador do faster-whisper (WhisperModel + BatchedInferencePipeline) sobre
//! `ct2rs_sys::Whisper` (CTranslate2). Só os caminhos usados pelo WhisperDesk.

use std::io::Write;
use std::path::Path;

use anyhow::{anyhow, Result};
use ct2rs_sys::{ComputeType, Config, Device, StorageView, WhisperOptions};

use super::features::{FeatureExtractor, Mel, NB_MAX_FRAMES, SAMPLING_RATE, TIME_PER_FRAME};
use super::tokenizer::{load_hf, Tokenizer};
use super::types::{DecodedSegment, DecodedWord};
use super::vad::{self, Speech, SpeechTimestampsMap, VadOptions};

const MAX_LENGTH: usize = 448;
const TIME_PRECISION: f64 = 0.02;
const INPUT_STRIDE: usize = 2;
const FRAMES_PER_SECOND: usize = SAMPLING_RATE / 160; // 100
const TOKENS_PER_SECOND: usize = SAMPLING_RATE / (160 * INPUT_STRIDE); // 50
const PREPEND: &str = "\"'“¿([{-";
const APPEND: &str = "\"'.。,，!！?？:：”)]}、";
const PUNCTUATION: &str = "\"'“¿([{-\"'.。,，!！?？:：”)]}、";

fn pyround(x: f64, n: i32) -> f64 {
    let m = 10f64.powi(n);
    (x * m).round_ties_even() / m
}

pub fn compression_ratio(text: &str) -> f64 {
    let b = text.as_bytes();
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    let _ = e.write_all(b);
    let c = e.finish().unwrap_or_default();
    if c.is_empty() {
        return 0.0;
    }
    b.len() as f64 / c.len() as f64
}

pub fn parse_compute(c: &str) -> ComputeType {
    match c {
        "float16" => ComputeType::FLOAT16,
        "int8_float16" => ComputeType::INT8_FLOAT16,
        "int8_float32" => ComputeType::INT8_FLOAT32,
        "int8_bfloat16" => ComputeType::INT8_BFLOAT16,
        "int8" => ComputeType::INT8,
        "int16" => ComputeType::INT16,
        "bfloat16" => ComputeType::BFLOAT16,
        "float32" => ComputeType::FLOAT32,
        "auto" => ComputeType::AUTO,
        _ => ComputeType::DEFAULT,
    }
}

#[derive(Clone, Debug)]
pub struct TranscribeOptions {
    pub language: Option<String>,
    pub task: String,
    pub beam_size: usize,
    pub best_of: usize,
    pub patience: f32,
    pub length_penalty: f32,
    pub repetition_penalty: f32,
    pub no_repeat_ngram_size: usize,
    pub temperatures: Vec<f64>,
    pub compression_ratio_threshold: Option<f64>,
    pub log_prob_threshold: Option<f64>,
    pub no_speech_threshold: Option<f64>,
    pub condition_on_previous_text: bool,
    pub prompt_reset_on_temperature: f64,
    pub initial_prompt: Option<String>,
    pub hotwords: Option<String>,
    pub word_timestamps: bool,
    pub without_timestamps: bool,
    pub hallucination_silence_threshold: Option<f64>,
    pub vad: Option<VadOptions>,
}

impl Default for TranscribeOptions {
    fn default() -> Self {
        Self {
            language: None,
            task: "transcribe".into(),
            beam_size: 5,
            best_of: 5,
            patience: 1.0,
            length_penalty: 1.0,
            repetition_penalty: 1.0,
            no_repeat_ngram_size: 0,
            temperatures: vec![0.0, 0.2, 0.4, 0.6, 0.8, 1.0],
            compression_ratio_threshold: Some(2.4),
            log_prob_threshold: Some(-1.0),
            no_speech_threshold: Some(0.6),
            condition_on_previous_text: true,
            prompt_reset_on_temperature: 0.5,
            initial_prompt: None,
            hotwords: None,
            word_timestamps: false,
            without_timestamps: false,
            hallucination_silence_threshold: None,
            vad: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TranscriptionInfo {
    pub language: String,
    pub language_probability: f64,
    pub duration: f64,
    pub duration_after_vad: f64,
}

/// Sub-segmento de trabalho (dict do faster-whisper).
#[derive(Clone, Debug)]
struct Sub {
    seek: usize,
    start: f64,
    end: f64,
    tokens: Vec<usize>,
    words: Vec<DecodedWord>,
}

#[derive(Clone, Debug)]
struct AlignWord {
    word: String,
    tokens: Vec<usize>,
    start: f64,
    end: f64,
    probability: f64,
}

struct Decoded {
    tokens: Vec<usize>,
    no_speech_prob: f64,
    avg_logprob: f64,
    temperature: f64,
    compression_ratio: f64,
}

pub struct WhisperModel {
    model: ct2rs_sys::Whisper,
    hf: tokenizers::Tokenizer,
    fe: FeatureExtractor,
    pub multilingual: bool,
}

fn det_parse(d: &ct2rs_sys::DetectionResult) -> (String, f64) {
    // Campos privados no binding: lê pela representação Debug (`DetectionResult { language: "<|pt|>", probability: 0.9 }`).
    let s = format!("{d:?}");
    let lang = s.split("language: \"").nth(1).and_then(|r| r.split('"').next()).unwrap_or("").to_string();
    let prob = s
        .split("probability: ")
        .nth(1)
        .and_then(|r| r.trim_end_matches(|c: char| c == '}' || c.is_whitespace()).parse::<f64>().ok())
        .unwrap_or(0.0);
    (lang, prob)
}

impl WhisperModel {
    pub fn load(model_dir: &Path, device: &str, compute_type: &str, cpu_threads: usize) -> Result<Self> {
        let cfg = Config {
            device: if device == "cuda" { Device::CUDA } else { Device::CPU },
            compute_type: parse_compute(compute_type),
            device_indices: vec![0],
            num_threads_per_replica: cpu_threads,
            ..Default::default()
        };
        let model = ct2rs_sys::Whisper::new(model_dir, cfg)?;
        let hf = load_hf(model_dir)?;
        let n_mels = model.n_mels();
        let multilingual = model.is_multilingual();
        Ok(Self { model, hf, fe: FeatureExtractor::new(n_mels), multilingual })
    }

    pub fn n_mels(&self) -> usize {
        self.fe.n_mels
    }

    fn tokenizer(&self, task: &str, language: &str) -> Result<Tokenizer> {
        Tokenizer::new(self.hf.clone(), self.multilingual, task, language)
    }

    fn encode(&self, batch: &mut [f32], b: usize) -> Result<StorageView<'static>> {
        let shape = [b, self.fe.n_mels, NB_MAX_FRAMES];
        let sv = StorageView::new(&shape, batch, Device::CPU)?;
        self.model.encode(&sv, false)
    }

    fn tokens_str(&self, tk: &Tokenizer, ids: &[usize]) -> Vec<String> {
        ids.iter().map(|&i| tk.id_to_token(i)).collect()
    }

    /// Detecta o idioma no primeiro trecho de 30 s das features (language_detection_segments=1).
    fn detect_language_window(&self, window: &mut [f32]) -> Result<(String, f64)> {
        let enc = self.encode(window, 1)?;
        let res = self.model.detect_language(&enc)?;
        let first = res.first().and_then(|v| v.first()).ok_or_else(|| anyhow!("detect_language vazio"))?;
        let (tok, p) = det_parse(first);
        let lang = tok.trim_start_matches("<|").trim_end_matches("|>").to_string();
        Ok((lang, p))
    }

    fn get_prompt(&self, tk: &Tokenizer, previous: &[usize], without_timestamps: bool, hotwords: Option<&str>) -> Vec<usize> {
        let mut prompt = Vec::new();
        let hot = hotwords.filter(|h| !h.is_empty());
        if !previous.is_empty() || hot.is_some() {
            prompt.push(tk.sot_prev);
            if let Some(h) = hot {
                let mut ht = tk.encode(&format!(" {}", h.trim()));
                if ht.len() >= MAX_LENGTH / 2 {
                    ht.truncate(MAX_LENGTH / 2 - 1);
                }
                prompt.extend(ht);
            }
            if !previous.is_empty() {
                let n = MAX_LENGTH / 2 - 1;
                let s = previous.len().saturating_sub(n);
                prompt.extend_from_slice(&previous[s..]);
            }
        }
        prompt.extend(tk.sot_sequence());
        if without_timestamps {
            prompt.push(tk.no_timestamps);
        }
        prompt
    }

    #[allow(clippy::too_many_arguments)]
    fn split_by_timestamps(
        &self,
        tk: &Tokenizer,
        tokens: &[usize],
        time_offset: f64,
        segment_size: usize,
        segment_duration: f64,
        mut seek: usize,
    ) -> (Vec<Sub>, usize, bool) {
        let tb = tk.timestamp_begin();
        let mut cur = Vec::new();
        let n = tokens.len();
        let single_ending = n >= 2 && tokens[n - 2] < tb && tb <= tokens[n - 1];
        let consecutive: Vec<usize> = (1..n).filter(|&i| tokens[i] >= tb && tokens[i - 1] >= tb).collect();
        if !consecutive.is_empty() {
            let mut slices = consecutive.clone();
            if single_ending {
                slices.push(n);
            }
            let mut last = 0;
            for &cs in &slices {
                let sl = &tokens[last..cs];
                let st = sl[0] as f64 - tb as f64;
                let en = *sl.last().unwrap() as f64 - tb as f64;
                cur.push(Sub {
                    seek,
                    start: time_offset + st * TIME_PRECISION,
                    end: time_offset + en * TIME_PRECISION,
                    tokens: sl.to_vec(),
                    words: Vec::new(),
                });
                last = cs;
            }
            if single_ending {
                seek += segment_size;
            } else {
                let pos = tokens[last - 1].saturating_sub(tb);
                seek += pos * INPUT_STRIDE;
            }
        } else {
            let mut duration = segment_duration;
            let ts: Vec<usize> = tokens.iter().copied().filter(|&t| t >= tb).collect();
            if let Some(&l) = ts.last() {
                if l != tb {
                    duration = (l - tb) as f64 * TIME_PRECISION;
                }
            }
            cur.push(Sub { seek, start: time_offset, end: time_offset + duration, tokens: tokens.to_vec(), words: Vec::new() });
            seek += segment_size;
        }
        (cur, seek, single_ending)
    }

    fn find_alignment(
        &self,
        tk: &Tokenizer,
        text_tokens: &[Vec<usize>],
        enc: &StorageView,
        num_frames: &[usize],
    ) -> Result<Vec<Vec<AlignWord>>> {
        if text_tokens.is_empty() {
            return Ok(Vec::new());
        }
        let results = self.model.align(enc, &tk.sot_sequence(), text_tokens, num_frames, 7)?;
        let mut out = Vec::new();
        for (r, tt) in results.iter().zip(text_tokens) {
            let probs = &r.text_token_probs;
            let text_idx: Vec<i64> = r.alignments.iter().map(|a| a.token_x).collect();
            let time_idx: Vec<i64> = r.alignments.iter().map(|a| a.frame_x).collect();
            let mut with_eot = tt.clone();
            with_eot.push(tk.eot);
            let (words, word_tokens) = tk.split_to_word_tokens(&with_eot);
            if word_tokens.len() <= 1 {
                out.push(Vec::new());
                continue;
            }
            let mut bounds = vec![0usize];
            let mut acc = 0;
            for t in &word_tokens[..word_tokens.len() - 1] {
                acc += t.len();
                bounds.push(acc);
            }
            if bounds.len() <= 1 {
                out.push(Vec::new());
                continue;
            }
            let mut jump_times = Vec::new();
            for i in 0..text_idx.len() {
                let jump = i == 0 || text_idx[i] - text_idx[i - 1] != 0;
                if jump {
                    jump_times.push(time_idx[i] as f64 / TOKENS_PER_SECOND as f64);
                }
            }
            let jt = |i: usize| -> f64 { jump_times.get(i).or(jump_times.last()).copied().unwrap_or(0.0) };
            let mut ws = Vec::new();
            for k in 0..bounds.len() - 1 {
                let (i, j) = (bounds[k], bounds[k + 1]);
                let sl = &probs[i.min(probs.len())..j.min(probs.len())];
                let p = if sl.is_empty() { f64::NAN } else { sl.iter().map(|&v| v as f64).sum::<f64>() / sl.len() as f64 };
                ws.push(AlignWord { word: words[k].clone(), tokens: word_tokens[k].clone(), start: jt(i), end: jt(j), probability: p });
            }
            out.push(ws);
        }
        Ok(out)
    }

    fn add_word_timestamps(
        &self,
        segments: &mut [Vec<Sub>],
        tk: &Tokenizer,
        enc: &StorageView,
        num_frames: &[usize],
        mut last_speech: f64,
        independent: bool,
    ) -> Result<f64> {
        if segments.is_empty() {
            return Ok(last_speech);
        }
        let mut text_tokens = Vec::new();
        let mut per_seg: Vec<Vec<Vec<usize>>> = Vec::new();
        for seg in segments.iter() {
            let st: Vec<Vec<usize>> = seg.iter().map(|s| s.tokens.iter().copied().filter(|&t| t < tk.eot).collect()).collect();
            text_tokens.push(st.iter().flatten().copied().collect::<Vec<_>>());
            per_seg.push(st);
        }
        let mut alignments = self.find_alignment(tk, &text_tokens, enc, num_frames)?;
        let mut medmax = Vec::new();
        for al in alignments.iter_mut() {
            let mut d: Vec<f64> = al.iter().map(|w| w.end - w.start).filter(|&x| x != 0.0).collect();
            let median = if d.is_empty() {
                0.0
            } else {
                d.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let n = d.len();
                if n % 2 == 1 { d[n / 2] } else { (d[n / 2 - 1] + d[n / 2]) / 2.0 }
            };
            let median = median.min(0.7);
            let max_d = median * 2.0;
            if !d.is_empty() {
                let marks = ".。!！?？";
                for i in 1..al.len() {
                    if al[i].end - al[i].start > max_d {
                        if marks.contains(al[i].word.as_str()) {
                            al[i].end = al[i].start + max_d;
                        } else if marks.contains(al[i - 1].word.as_str()) {
                            al[i].start = al[i].end - max_d;
                        }
                    }
                }
            }
            merge_punctuations(al, PREPEND, APPEND);
            medmax.push((median, max_d));
        }
        for (si, seg) in segments.iter_mut().enumerate() {
            if independent {
                // janelas sem relação temporal entre si (revisão): cada uma começa do zero
                last_speech = 0.0;
            }
            let mut wi = 0;
            let time_offset = seg[0].seek as f64 / FRAMES_PER_SECOND as f64;
            let (median, max_d) = medmax.get(si).copied().unwrap_or((0.0, 0.0));
            let empty = Vec::new();
            let al = alignments.get(si).unwrap_or(&empty);
            for (ssi, sub) in seg.iter_mut().enumerate() {
                let mut saved = 0;
                let mut words: Vec<DecodedWord> = Vec::new();
                while wi < al.len() && saved < per_seg[si][ssi].len() {
                    let t = &al[wi];
                    if !t.word.is_empty() {
                        words.push(DecodedWord {
                            word: t.word.clone(),
                            start: pyround(time_offset + t.start, 2),
                            end: pyround(time_offset + t.end, 2),
                            probability: t.probability,
                        });
                    }
                    saved += t.tokens.len();
                    wi += 1;
                }
                if !words.is_empty() {
                    if words[0].end - last_speech > median * 4.0
                        && (words[0].end - words[0].start > max_d
                            || (words.len() > 1 && words[1].end - words[0].start > max_d * 2.0))
                    {
                        if words.len() > 1 && words[1].end - words[1].start > max_d {
                            let boundary = (words[1].end / 2.0).max(words[1].end - max_d);
                            words[0].end = boundary;
                            words[1].start = boundary;
                        }
                        words[0].start = (words[0].end - max_d).max(0.0);
                    }
                    if sub.start < words[0].end && sub.start - 0.5 > words[0].start {
                        words[0].start = (words[0].end - median).min(sub.start).max(0.0);
                    } else {
                        sub.start = words[0].start;
                    }
                    let l = words.len() - 1;
                    if sub.end > words[l].start && sub.end + 0.5 < words[l].end {
                        words[l].end = (words[l].start + median).max(sub.end);
                    } else {
                        sub.end = words[l].end;
                    }
                    last_speech = sub.end;
                }
                sub.words = words;
            }
        }
        Ok(last_speech)
    }

    fn base_options(&self, o: &TranscribeOptions, tk: &Tokenizer, max_length: usize) -> WhisperOptions {
        WhisperOptions {
            beam_size: o.beam_size,
            patience: o.patience,
            length_penalty: o.length_penalty,
            repetition_penalty: o.repetition_penalty,
            no_repeat_ngram_size: o.no_repeat_ngram_size,
            max_length,
            return_scores: true,
            return_no_speech_prob: true,
            suppress_blank: true,
            suppress_tokens: tk.suppressed_tokens(),
            ..Default::default()
        }
    }

    fn generate_with_fallback(&self, enc: &StorageView, prompt: &[usize], tk: &Tokenizer, o: &TranscribeOptions) -> Result<Decoded> {
        let mut all: Vec<Decoded> = Vec::new();
        let mut below: Vec<usize> = Vec::new();
        let prompt_s = vec![self.tokens_str(tk, prompt)];
        let mut last_t = 0.0;
        for &t in &o.temperatures {
            last_t = t;
            let mut wo = self.base_options(o, tk, MAX_LENGTH);
            wo.max_initial_timestamp_index = (1.0f64 / TIME_PRECISION).round() as usize;
            if t > 0.0 {
                wo.beam_size = 1;
                wo.num_hypotheses = o.best_of;
                wo.sampling_topk = 0;
                wo.sampling_temperature = t as f32;
            }
            let r = self.model.generate(enc, &prompt_s, &wo)?.into_iter().next().ok_or_else(|| anyhow!("generate vazio"))?;
            let tokens = r.sequences_ids.first().cloned().unwrap_or_default();
            let seq_len = tokens.len() as f64;
            let score = r.scores.first().copied().unwrap_or(0.0) as f64;
            let avg = score * seq_len.powf(o.length_penalty as f64) / (seq_len + 1.0);
            let text = tk.decode(&tokens);
            let cr = compression_ratio(text.trim());
            let d = Decoded { tokens, no_speech_prob: r.no_speech_prob as f64, avg_logprob: avg, temperature: t, compression_ratio: cr };
            let mut needs = false;
            if let Some(th) = o.compression_ratio_threshold {
                if cr > th {
                    needs = true;
                } else {
                    below.push(all.len());
                }
            }
            if let Some(lp) = o.log_prob_threshold {
                if avg < lp {
                    needs = true;
                }
            }
            if let (Some(ns), Some(lp)) = (o.no_speech_threshold, o.log_prob_threshold) {
                if d.no_speech_prob > ns && avg < lp {
                    needs = false;
                }
            }
            all.push(d);
            if !needs {
                return Ok(all.pop().unwrap());
            }
        }
        let pool: Vec<usize> = if below.is_empty() { (0..all.len()).collect() } else { below };
        let mut best = pool[0];
        for &i in &pool {
            if all[i].avg_logprob > all[best].avg_logprob {
                best = i;
            }
        }
        let mut d = all.swap_remove(best);
        d.temperature = last_t;
        Ok(d)
    }

    /// `WhisperModel.transcribe` (modo sequencial).
    pub fn transcribe_sequential(
        &self,
        audio: &[f32],
        o: &TranscribeOptions,
        on_seg: &mut dyn FnMut(&DecodedSegment) -> Result<()>,
    ) -> Result<(Vec<DecodedSegment>, TranscriptionInfo)> {
        let duration = audio.len() as f64 / SAMPLING_RATE as f64;
        let (speech, audio_v): (Option<Vec<Speech>>, std::borrow::Cow<[f32]>) = match &o.vad {
            Some(v) => {
                let sc = vad::get_speech_timestamps(audio, v)?;
                let a = vad::collect_chunks(audio, &sc);
                (Some(sc), std::borrow::Cow::Owned(a))
            }
            None => (None, std::borrow::Cow::Borrowed(audio)),
        };
        let duration_after_vad = audio_v.len() as f64 / SAMPLING_RATE as f64;
        let features = self.fe.compute(&audio_v, 160);
        let content_frames = features.n_frames.saturating_sub(1);
        let (language, lprob) = self.resolve_language(o, || features.window(0, NB_MAX_FRAMES, NB_MAX_FRAMES))?;
        let tk = self.tokenizer(&o.task, &language)?;
        let info = TranscriptionInfo { language: language.clone(), language_probability: lprob, duration, duration_after_vad };

        let map = speech.as_ref().filter(|s| !s.is_empty()).map(|sc| SpeechTimestampsMap::new(sc));
        let segs = self.generate_segments(&features, content_frames, &tk, o, map.as_ref(), on_seg)?;
        Ok((segs, info))
    }

    fn resolve_language(&self, o: &TranscribeOptions, window: impl FnOnce() -> Vec<f32>) -> Result<(String, f64)> {
        match &o.language {
            Some(l) => {
                if !self.multilingual && l != "en" {
                    Ok(("en".into(), 1.0))
                } else {
                    Ok((l.clone(), 1.0))
                }
            }
            None => {
                if !self.multilingual {
                    Ok(("en".into(), 1.0))
                } else {
                    let mut w = window();
                    self.detect_language_window(&mut w)
                }
            }
        }
    }

    fn generate_segments(
        &self,
        features: &Mel,
        content_frames: usize,
        tk: &Tokenizer,
        o: &TranscribeOptions,
        map: Option<&SpeechTimestampsMap>,
        on_seg: &mut dyn FnMut(&DecodedSegment) -> Result<()>,
    ) -> Result<Vec<DecodedSegment>> {
        let content_duration = content_frames as f64 * TIME_PER_FRAME;
        let mut out = Vec::new();
        let mut seek = 0usize;
        let seek_clip_end = content_frames;
        let mut all_tokens: Vec<usize> = Vec::new();
        let mut prompt_reset_since = 0usize;
        if let Some(p) = &o.initial_prompt {
            all_tokens.extend(tk.encode(&format!(" {}", p.trim())));
        }
        let mut last_speech = 0.0f64;
        while seek < seek_clip_end {
            let time_offset = seek as f64 * TIME_PER_FRAME;
            let window_end_time = (seek + NB_MAX_FRAMES) as f64 * TIME_PER_FRAME;
            let segment_size = NB_MAX_FRAMES.min(content_frames - seek).min(seek_clip_end - seek);
            let mut seg_feat = features.window(seek, seek + segment_size, NB_MAX_FRAMES);
            let segment_duration = segment_size as f64 * TIME_PER_FRAME;
            let previous: Vec<usize> = all_tokens[prompt_reset_since.min(all_tokens.len())..].to_vec();
            let enc = self.encode(&mut seg_feat, 1)?;
            let prompt = self.get_prompt(tk, &previous, o.without_timestamps, o.hotwords.as_deref());
            let res = self.generate_with_fallback(&enc, &prompt, tk, o)?;
            if let Some(ns) = o.no_speech_threshold {
                let mut skip = res.no_speech_prob > ns;
                if let Some(lp) = o.log_prob_threshold {
                    if res.avg_logprob > lp {
                        skip = false;
                    }
                }
                if skip {
                    seek += segment_size;
                    continue;
                }
            }
            let previous_seek = seek;
            let (mut cur, new_seek, single_ending) =
                self.split_by_timestamps(tk, &res.tokens, time_offset, segment_size, segment_duration, seek);
            seek = new_seek;
            if o.word_timestamps {
                let mut wrap = vec![cur];
                self.add_word_timestamps(&mut wrap, tk, &enc, &[segment_size], last_speech, false)?;
                cur = wrap.pop().unwrap();
                if !single_ending {
                    if let Some(lwe) = get_end(&cur) {
                        if lwe > time_offset {
                            seek = (lwe * FRAMES_PER_SECOND as f64).round_ties_even() as usize;
                        }
                    }
                }
                if let Some(th) = o.hallucination_silence_threshold {
                    let first = cur.iter().find(|s| !s.words.is_empty());
                    if let Some(f) = first {
                        if is_anomaly(Some(f)) {
                            let gap = f.start - time_offset;
                            if gap > th {
                                seek = previous_seek + (gap * FRAMES_PER_SECOND as f64).round_ties_even() as usize;
                                continue;
                            }
                        }
                    }
                    let mut hal_last_end = last_speech;
                    let mut si = 0;
                    while si < cur.len() {
                        if cur[si].words.is_empty() {
                            si += 1;
                            continue;
                        }
                        if is_anomaly(Some(&cur[si])) {
                            let next = cur[si + 1..].iter().find(|s| !s.words.is_empty());
                            let hal_next_start = match next {
                                Some(n) => n.words[0].start,
                                None => time_offset + segment_duration,
                            };
                            let s = &cur[si];
                            let silence_before =
                                s.start - hal_last_end > th || s.start < th || s.start - time_offset < 2.0;
                            let silence_after =
                                hal_next_start - s.end > th || is_anomaly(next) || window_end_time - s.end < 2.0;
                            if silence_before && silence_after {
                                seek = ((time_offset + 1.0).max(s.start) * FRAMES_PER_SECOND as f64).round_ties_even() as usize;
                                if content_duration - s.end < th {
                                    seek = content_frames;
                                }
                                cur.truncate(si);
                                break;
                            }
                        }
                        hal_last_end = cur[si].end;
                        si += 1;
                    }
                }
                if let Some(lwe) = get_end(&cur) {
                    last_speech = lwe;
                }
            }
            for s in &cur {
                let text = tk.decode(&s.tokens);
                if s.start == s.end || text.trim().is_empty() {
                    continue;
                }
                all_tokens.extend_from_slice(&s.tokens);
                let mut seg = DecodedSegment {
                    start: s.start,
                    end: s.end,
                    text,
                    words: s.words.clone(),
                    avg_logprob: res.avg_logprob,
                    no_speech_prob: res.no_speech_prob,
                    compression_ratio: res.compression_ratio,
                };
                if let Some(m) = map {
                    restore_one(&mut seg, m);
                }
                on_seg(&seg)?;
                out.push(seg);
            }
            if !o.condition_on_previous_text || res.temperature > o.prompt_reset_on_temperature {
                prompt_reset_since = all_tokens.len();
            }
        }
        Ok(out)
    }

    /// `BatchedInferencePipeline.transcribe`.
    pub fn transcribe_batched(
        &self,
        audio: &[f32],
        batch_size: usize,
        o: &TranscribeOptions,
        on_seg: &mut dyn FnMut(&DecodedSegment) -> Result<()>,
    ) -> Result<(Vec<DecodedSegment>, TranscriptionInfo)> {
        let duration = audio.len() as f64 / SAMPLING_RATE as f64;
        let mut vo = o.vad.unwrap_or_default();
        vo.max_speech_duration_s = 30.0;
        let clips = vad::get_speech_timestamps(audio, &vo)?;
        let (chunks, meta) = collect_chunks_max(audio, &clips, 30.0);
        let duration_after_vad = clips.iter().map(|c| c.end - c.start).sum::<usize>() as f64 / SAMPLING_RATE as f64;
        let n_mels = self.fe.n_mels;
        let features: Vec<Mel> = if duration_after_vad > 0.0 {
            chunks
                .iter()
                .map(|c| {
                    let m = self.fe.compute(c, 160);
                    let nf = m.n_frames.saturating_sub(1);
                    Mel { n_mels, n_frames: nf, data: (0..n_mels).flat_map(|r| m.data[r * m.n_frames..r * m.n_frames + nf].to_vec()).collect() }
                })
                .collect()
        } else {
            Vec::new()
        };
        let (language, lprob) = self.resolve_language(o, || {
            // concatena todas as features + coluna fictícia (-1.5) e recorta os primeiros 30 s
            let mut w = vec![0f32; n_mels * NB_MAX_FRAMES];
            let mut col = 0;
            for f in &features {
                let take = f.n_frames.min(NB_MAX_FRAMES - col);
                for m in 0..n_mels {
                    w[m * NB_MAX_FRAMES + col..m * NB_MAX_FRAMES + col + take]
                        .copy_from_slice(&f.data[m * f.n_frames..m * f.n_frames + take]);
                }
                col += take;
                if col >= NB_MAX_FRAMES {
                    break;
                }
            }
            if col < NB_MAX_FRAMES {
                for m in 0..n_mels {
                    w[m * NB_MAX_FRAMES + col] = -1.5;
                }
            }
            w
        })?;
        let tk = self.tokenizer(&o.task, &language)?;
        let info = TranscriptionInfo { language, language_probability: lprob, duration, duration_after_vad };

        let prev = o.initial_prompt.as_deref().map(|p| tk.encode(p)).unwrap_or_default();
        let prompt = self.get_prompt(&tk, &prev, true, o.hotwords.as_deref());
        let prompt_s = self.tokens_str(&tk, &prompt);
        let ts_map = SpeechTimestampsMap::new(&clips);
        let mut last_speech = 0.0f64;
        let mut out = Vec::new();
        let bs = batch_size.max(1);
        let mut i = 0;
        while i < features.len() {
            let j = (i + bs).min(features.len());
            let b = j - i;
            let mut batch = Vec::with_capacity(b * n_mels * NB_MAX_FRAMES);
            for f in &features[i..j] {
                batch.extend(f.window(0, f.n_frames, NB_MAX_FRAMES));
            }
            let enc = self.encode(&mut batch, b)?;
            let prompts: Vec<Vec<String>> = (0..b).map(|_| prompt_s.clone()).collect();
            let mut wo = self.base_options(o, &tk, MAX_LENGTH);
            wo.sampling_temperature = o.temperatures.first().copied().unwrap_or(0.0) as f32;
            let results = self.model.generate(&enc, &prompts, &wo)?;
            let mut segmented: Vec<Vec<Sub>> = Vec::new();
            let mut extra: Vec<(f64, f64)> = Vec::new();
            let mut sizes = Vec::new();
            for (k, r) in results.iter().enumerate() {
                let md = &meta[i + k];
                let tokens = r.sequences_ids.first().cloned().unwrap_or_default();
                let seq_len = tokens.len() as f64;
                let score = r.scores.first().copied().unwrap_or(0.0) as f64;
                let avg = score * seq_len.powf(o.length_penalty as f64) / (seq_len + 1.0);
                let segment_size = (md.duration.ceil() as usize) * FRAMES_PER_SECOND;
                sizes.push(segment_size);
                let (mut subs, _, _) = self.split_by_timestamps(&tk, &tokens, md.offset, segment_size, md.duration, 0);
                let seek = (md.offset * FRAMES_PER_SECOND as f64) as usize;
                for s in subs.iter_mut() {
                    s.seek = seek;
                }
                segmented.push(subs);
                extra.push((avg, r.no_speech_prob as f64));
            }
            if o.word_timestamps {
                last_speech = self.add_word_timestamps(&mut segmented, &tk, &enc, &sizes, last_speech, false)?;
            }
            for (subs, (avg, nsp)) in segmented.into_iter().zip(extra) {
                for s in subs {
                    let text = tk.decode(&s.tokens);
                    let mut seg = DecodedSegment {
                        start: pyround(s.start, 3),
                        end: pyround(s.end, 3),
                        compression_ratio: compression_ratio(&text),
                        text,
                        words: if o.word_timestamps { s.words } else { Vec::new() },
                        avg_logprob: avg,
                        no_speech_prob: nsp,
                    };
                    restore_one(&mut seg, &ts_map);
                    on_seg(&seg)?;
                    out.push(seg);
                }
            }
            i = j;
        }
        Ok((out, info))
    }
}

/// Lote de janelas curtas (≤ 30 s) já passadas pelo encoder, para a revisão contextual: a mesma saída
/// do encoder atende a várias decodificações com prompts diferentes, todas em lote.
pub struct EncodedWindows {
    enc: StorageView<'static>,
    frames: Vec<usize>,
    durations: Vec<f64>,
    tk: Tokenizer,
}

impl EncodedWindows {
    pub fn len(&self) -> usize {
        self.frames.len()
    }
}

/// Resultado de uma janela: palavras com tempo relativo ao início da janela.
#[derive(Clone, Debug, Default)]
pub struct WindowDecode {
    pub words: Vec<DecodedWord>,
    pub avg_logprob: f64,
    pub no_speech_prob: f64,
    pub compression_ratio: f64,
}

/// Teto de tokens gerados por segundo de janela: fala rápida fica em ~7; acima disso é laço de repetição.
const REFINE_TOKENS_PER_S: f64 = 12.0;

impl WhisperModel {
    /// Mel + encoder de várias janelas de uma vez (cada uma ≤ 30 s). `language` None ⇒ detecção
    /// pela maioria das janelas do lote.
    pub fn encode_windows(&self, audios: &[&[f32]], language: Option<&str>, task: &str) -> Result<EncodedWindows> {
        let b = audios.len();
        if b == 0 {
            return Err(anyhow!("lote vazio"));
        }
        let n_mels = self.fe.n_mels;
        let mut batch = Vec::with_capacity(b * n_mels * NB_MAX_FRAMES);
        let mut frames = Vec::with_capacity(b);
        let mut durations = Vec::with_capacity(b);
        for a in audios {
            let m = self.fe.compute(a, 160);
            let nf = m.n_frames.saturating_sub(1).min(NB_MAX_FRAMES);
            batch.extend(m.window(0, nf, NB_MAX_FRAMES));
            frames.push(nf);
            durations.push((a.len() as f64 / SAMPLING_RATE as f64).min(30.0));
        }
        let enc = self.encode(&mut batch, b)?;
        let lang = if !self.multilingual {
            "en".to_string()
        } else if let Some(l) = language.filter(|l| !l.is_empty()) {
            l.to_string()
        } else {
            let res = self.model.detect_language(&enc)?;
            let mut votes: Vec<(String, usize)> = Vec::new();
            for r in &res {
                if let Some(first) = r.first() {
                    let l = det_parse(first).0.trim_start_matches("<|").trim_end_matches("|>").to_string();
                    match votes.iter_mut().find(|v| v.0 == l) {
                        Some(v) => v.1 += 1,
                        None => votes.push((l, 1)),
                    }
                }
            }
            votes.into_iter().max_by_key(|v| v.1).map(|v| v.0).unwrap_or_else(|| "en".into())
        };
        let tk = self.tokenizer(task, &lang)?;
        Ok(EncodedWindows { enc, frames, durations, tk })
    }

    /// Uma decodificação (beam, sem timestamps, sem fallback de temperatura) de cada janela do lote,
    /// cada uma com o seu prompt `(contexto anterior, hotwords)`, seguida do alinhamento das palavras.
    ///
    /// O CTranslate2 exige o <|startoftranscript|> na mesma posição em todo o lote: os prompts são
    /// igualados descartando os tokens mais antigos do contexto. Ou todas as janelas têm prompt, ou
    /// nenhuma tem (quem chama garante).
    pub fn decode_windows(&self, ew: &EncodedWindows, prompts: &[(Option<&str>, Option<&str>)], beam: usize) -> Result<Vec<WindowDecode>> {
        let tk = &ew.tk;
        let b = ew.len();
        if prompts.len() != b {
            return Err(anyhow!("decode_windows: {} prompts para {} janelas", prompts.len(), b));
        }
        let half = MAX_LENGTH / 2 - 1;
        let mut bodies: Vec<(Vec<usize>, Vec<usize>)> = prompts
            .iter()
            .map(|(p, h)| {
                let mut hot = h.filter(|h| !h.trim().is_empty()).map(|h| tk.encode(&format!(" {}", h.trim()))).unwrap_or_default();
                hot.truncate(half);
                let mut prev = p.filter(|p| !p.trim().is_empty()).map(|p| tk.encode(&format!(" {}", p.trim()))).unwrap_or_default();
                let keep = half.saturating_sub(hot.len());
                if prev.len() > keep {
                    prev.drain(..prev.len() - keep);
                }
                (hot, prev)
            })
            .collect();
        let target = bodies.iter().map(|(h, p)| h.len() + p.len()).min().unwrap_or(0);
        if target == 0 && bodies.iter().any(|(h, p)| h.len() + p.len() > 0) {
            return Err(anyhow!("decode_windows: lote mistura janelas com e sem prompt"));
        }
        for (hot, prev) in bodies.iter_mut() {
            let mut excess = hot.len() + prev.len() - target;
            let d = excess.min(prev.len());
            prev.drain(..d);
            excess -= d;
            hot.truncate(hot.len() - excess);
        }
        let sot = tk.sot_sequence();
        let token_prompts: Vec<Vec<usize>> = bodies
            .iter()
            .map(|(hot, prev)| {
                let mut v = Vec::with_capacity(target + sot.len() + 2);
                if target > 0 {
                    v.push(tk.sot_prev);
                    v.extend_from_slice(hot);
                    v.extend_from_slice(prev);
                }
                v.extend_from_slice(&sot);
                v.push(tk.no_timestamps);
                v
            })
            .collect();
        let prompt_s: Vec<Vec<String>> = token_prompts.iter().map(|p| self.tokens_str(tk, p)).collect();
        let longest = ew.durations.iter().cloned().fold(0.0, f64::max);
        let gen_cap = (longest * REFINE_TOKENS_PER_S).ceil() as usize + 16;
        // no CTranslate2, a geração do Whisper vai até min(max_length/2, max_length - prompt)
        let max_length = (2 * gen_cap).max(token_prompts[0].len() + gen_cap).min(MAX_LENGTH);
        let o = TranscribeOptions { beam_size: beam.max(1), ..Default::default() };
        let wo = self.base_options(&o, tk, max_length);
        let results = self.model.generate(&ew.enc, &prompt_s, &wo)?;
        let mut out: Vec<WindowDecode> = Vec::with_capacity(b);
        let mut subs: Vec<Vec<Sub>> = Vec::with_capacity(b);
        for (k, r) in results.iter().enumerate() {
            let tokens: Vec<usize> = r.sequences_ids.first().cloned().unwrap_or_default().into_iter().filter(|&t| t < tk.eot).collect();
            let seq_len = tokens.len() as f64;
            let score = r.scores.first().copied().unwrap_or(0.0) as f64;
            let avg = score * seq_len.powf(o.length_penalty as f64) / (seq_len + 1.0);
            let text = tk.decode(&tokens);
            out.push(WindowDecode {
                words: Vec::new(),
                avg_logprob: avg,
                no_speech_prob: r.no_speech_prob as f64,
                compression_ratio: compression_ratio(text.trim()),
            });
            subs.push(vec![Sub { seek: 0, start: 0.0, end: ew.durations[k], tokens, words: Vec::new() }]);
        }
        if subs.iter().any(|s| !s[0].tokens.is_empty()) {
            self.add_word_timestamps(&mut subs, tk, &ew.enc, &ew.frames, 0.0, true)?;
        }
        for (d, s) in out.iter_mut().zip(subs) {
            d.words = s.into_iter().next().map(|x| x.words).unwrap_or_default();
        }
        Ok(out)
    }
}

fn get_end(segs: &[Sub]) -> Option<f64> {
    for s in segs.iter().rev() {
        if let Some(w) = s.words.last() {
            return Some(w.end);
        }
    }
    segs.last().map(|s| s.end)
}

fn word_anomaly(w: &DecodedWord) -> f64 {
    let d = w.end - w.start;
    let mut s = 0.0;
    if w.probability < 0.15 {
        s += 1.0;
    }
    if d < 0.133 {
        s += (0.133 - d) * 15.0;
    }
    if d > 2.0 {
        s += d - 2.0;
    }
    s
}

fn is_anomaly(seg: Option<&Sub>) -> bool {
    let Some(seg) = seg else { return false };
    if seg.words.is_empty() {
        return false;
    }
    let words: Vec<&DecodedWord> = seg.words.iter().filter(|w| !PUNCTUATION.contains(w.word.as_str())).take(8).collect();
    let score: f64 = words.iter().map(|w| word_anomaly(w)).sum();
    score >= 3.0 || score + 0.01 >= words.len() as f64
}

fn merge_punctuations(al: &mut [AlignWord], prepended: &str, appended: &str) {
    if al.len() < 2 {
        return;
    }
    let mut i = al.len() as isize - 2;
    let mut j = al.len() - 1;
    while i >= 0 {
        let iu = i as usize;
        let prev_word = al[iu].word.clone();
        if prev_word.starts_with(' ') && prepended.contains(prev_word.trim()) {
            let ptoks = std::mem::take(&mut al[iu].tokens);
            let f = &mut al[j];
            f.word = format!("{}{}", prev_word, f.word);
            let mut t = ptoks;
            t.extend(f.tokens.iter().copied());
            f.tokens = t;
            al[iu].word.clear();
        } else {
            j = iu;
        }
        i -= 1;
    }
    let mut i = 0;
    let mut j = 1;
    while j < al.len() {
        let follow = al[j].word.clone();
        if !al[i].word.ends_with(' ') && appended.contains(follow.as_str()) {
            let ftoks = std::mem::take(&mut al[j].tokens);
            al[i].word.push_str(&follow);
            al[i].tokens.extend(ftoks);
            al[j].word.clear();
        } else {
            i = j;
        }
        j += 1;
    }
}

struct ChunkMeta {
    offset: f64,
    duration: f64,
}

fn collect_chunks_max(audio: &[f32], chunks: &[Speech], max_duration: f64) -> (Vec<Vec<f32>>, Vec<ChunkMeta>) {
    let sr = SAMPLING_RATE as f64;
    if chunks.is_empty() {
        return (vec![Vec::new()], vec![ChunkMeta { offset: 0.0, duration: 0.0 }]);
    }
    let mut out = Vec::new();
    let mut meta = Vec::new();
    let mut cur_dur = 0usize;
    let mut total = 0usize;
    let mut cur: Vec<f32> = Vec::new();
    let sl = |c: &Speech| &audio[c.start.min(audio.len())..c.end.min(audio.len())];
    for c in chunks {
        if (cur_dur + c.end - c.start) as f64 > max_duration * sr {
            out.push(std::mem::take(&mut cur));
            meta.push(ChunkMeta { offset: total as f64 / sr, duration: cur_dur as f64 / sr });
            total += cur_dur;
            cur = sl(c).to_vec();
            cur_dur = c.end - c.start;
        } else {
            cur.extend_from_slice(sl(c));
            cur_dur += c.end - c.start;
        }
    }
    out.push(cur);
    meta.push(ChunkMeta { offset: total as f64 / sr, duration: cur_dur as f64 / sr });
    (out, meta)
}

fn restore_one(seg: &mut DecodedSegment, m: &SpeechTimestampsMap) {
    if !seg.words.is_empty() {
        for w in seg.words.iter_mut() {
            let mid = (w.start + w.end) / 2.0;
            let ci = m.chunk_index(mid, false);
            w.start = m.original_time(w.start, Some(ci), false);
            w.end = m.original_time(w.end, Some(ci), false);
        }
        seg.start = seg.words[0].start;
        seg.end = seg.words.last().unwrap().end;
    } else {
        seg.start = m.original_time(seg.start, None, false);
        seg.end = m.original_time(seg.end, None, true);
    }
}
