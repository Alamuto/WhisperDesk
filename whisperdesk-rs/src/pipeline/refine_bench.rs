//! Benchmark da revisão contextual (só em `cargo test`, ignorado por padrão).
//!
//!   $env:RB_WAV="...\mix0.wav"; $env:RB_TRUTH="...\corpus.txt"; $env:RB_OUT="...\r.json"
//!   cargo test --release --features cuda --bin WhisperDesk refine_bench -- --ignored --nocapture
//!
//! Transcreve o WAV como o worker faz, roda a revisão sobre os segmentos e mede tempo, número de
//! decodificações e WER (antes e depois de aceitar todas as sugestões) contra o texto de referência.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Map, Value};

use super::refine::{self, norm_tok};
use super::types::{Segment, Word};
use super::worker::{Emit, Engine};

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|s| !s.is_empty())
}

fn toks(s: &str) -> Vec<String> {
    s.split_whitespace().map(norm_tok).filter(|t| !t.is_empty()).collect()
}

pub fn wer(truth: &[String], hyp: &[String]) -> f64 {
    let (n, m) = (truth.len(), hyp.len());
    let mut prev: Vec<usize> = (0..=m).collect();
    for i in 1..=n {
        let mut cur = vec![i; m + 1];
        for j in 1..=m {
            let sub = prev[j - 1] + usize::from(truth[i - 1] != hyp[j - 1]);
            cur[j] = sub.min(prev[j] + 1).min(cur[j - 1] + 1);
        }
        prev = cur;
    }
    prev[m] as f64 / n.max(1) as f64
}

/// Como o worker grava: posse por ponto médio, re-segmentação por frases, palavras em ms.
fn to_segments(raw: &[super::types::DecodedSegment]) -> Vec<Segment> {
    let work = super::segmenter::resegment(super::worker::owned_segments(raw, 0, i64::MAX, 0));
    work.into_iter()
        .enumerate()
        .map(|(i, s)| Segment {
            start_ms: s.start_ms,
            end_ms: s.end_ms,
            text: s.text,
            avg_logprob: s.avg_logprob,
            no_speech_prob: s.no_speech_prob,
            words: s.words.into_iter().map(|w| Word(w.start_ms, w.end_ms, w.word, w.prob)).collect(),
            key: (0, i as i64),
            ..Default::default()
        })
        .collect()
}

#[test]
#[ignore]
fn refine_bench() {
    let wav = PathBuf::from(env("RB_WAV").expect("RB_WAV"));
    let truth_txt = std::fs::read_to_string(env("RB_TRUTH").expect("RB_TRUTH")).unwrap();
    let repeat: usize = env("RB_REPEAT").and_then(|s| s.parse().ok()).unwrap_or(1);
    let truth: Vec<String> = toks(&truth_txt.repeat(repeat));
    let size = env("RB_MODEL").unwrap_or_else(|| "large-v3-turbo".into());
    let task = env("RB_TASK").unwrap_or_else(|| "transcribe".into());
    let gpu = env("RB_DEVICE").map(|d| d != "cpu").unwrap_or(true);
    let emit: Emit = Arc::new(|k: &str, v: Value| {
        if k == "log" || k == "engine" || k == "degraded" {
            eprintln!("[{k}] {v}");
        }
    });
    let mp = super::models::ensure_model(&size, &crate::paths::models_dir(), |_, _| {}, None).unwrap();
    let mut cfg = Map::new();
    cfg.insert("compute_type".into(), json!("float16"));
    let mut eng = Engine::new(mp, &size, &cfg, gpu, emit);
    let cancel = AtomicBool::new(false);
    let audio = super::planner::read_wav(&wav, 0, i64::MAX).unwrap();

    // aquece (carrega o modelo) fora da medição
    let _ = eng.transcribe(&audio[..16000 * 5], Some("pt"), &task, None, &mut |_| {}, &cancel).unwrap();

    let t0 = Instant::now();
    let (raw, _) = eng.transcribe(&audio, Some("pt"), &task, None, &mut |_| {}, &cancel).unwrap();
    let t_trans = t0.elapsed().as_secs_f64();
    let segs = to_segments(&raw);
    let hyp0: Vec<String> = segs.iter().flat_map(|s| toks(&s.text)).collect();
    let wer0 = wer(&truth, &hyp0);
    let suspects = refine::find_suspects(&segs).len();

    let t1 = Instant::now();
    let (found, decodes) = run_refine(&mut eng, &segs, &wav, &cancel, &task);
    let t_ref = t1.elapsed().as_secs_f64();

    let mut fixed = segs.clone();
    let by_key: std::collections::HashMap<_, _> = found.iter().map(|f| (f.0, f.1.clone())).collect();
    for s in fixed.iter_mut() {
        if let Some(t) = by_key.get(&s.key) {
            s.text = t.clone();
        }
    }
    let hyp1: Vec<String> = fixed.iter().flat_map(|s| toks(&s.text)).collect();
    let wer1 = wer(&truth, &hyp1);
    // por sugestão: melhora (+) ou piora (-) local, medida pelo WER global com só ela aplicada
    let mut per = Vec::new();
    for f in &found {
        let mut one = segs.clone();
        let i = one.iter().position(|s| s.key == f.0).unwrap();
        let orig = one[i].text.clone();
        one[i].text = f.1.clone();
        let h: Vec<String> = one.iter().flat_map(|s| toks(&s.text)).collect();
        let delta = (wer0 - wer(&truth, &h)) * truth.len() as f64;
        per.push(json!({"key": f.0.1, "orig": orig, "new": f.1, "gain_words": delta.round(), "p0": f.3, "p1": f.4}));
    }
    let good = per.iter().filter(|p| p["gain_words"].as_f64().unwrap() > 0.0).count();
    let bad = per.iter().filter(|p| p["gain_words"].as_f64().unwrap() < 0.0).count();
    let audio_s = audio.len() as f64 / 16000.0;
    let out = json!({
        "wav": wav, "audio_s": audio_s, "segments": segs.len(), "suspects": suspects,
        "transcribe_s": t_trans, "refine_s": t_ref, "decodes": decodes,
        "suggestions": found.len(), "good": good, "bad": bad,
        "wer_before": wer0, "wer_after": wer1, "per": per,
    });
    eprintln!(
        "\n=== {:.0}s de áudio · {} segmentos · {} suspeitos\n    transcrição {:.1}s · revisão {:.1}s ({} decodificações)\n    {} sugestões ({} melhoram, {} pioram) · WER {:.2}% → {:.2}%",
        audio_s, segs.len(), suspects, t_trans, t_ref, decodes, found.len(), good, bad, wer0 * 100.0, wer1 * 100.0
    );
    if let Some(p) = env("RB_OUT") {
        std::fs::write(p, serde_json::to_string_pretty(&out).unwrap()).unwrap();
    }
}

/// Revisão como no worker; devolve as sugestões e o número de decodificações em lote.
fn run_refine(eng: &mut Engine, segs: &[Segment], wav: &std::path::Path, cancel: &AtomicBool, task: &str) -> (Vec<refine::Found>, usize) {
    struct Counting<'a>(super::worker::EngineRefiner<'a>, usize);
    impl refine::RefineBackend for Counting<'_> {
        fn batch_size(&self) -> usize {
            self.0.batch_size()
        }
        fn encode(&mut self, a: &[&[f32]]) -> anyhow::Result<()> {
            let t = Instant::now();
            let r = self.0.encode(a);
            let secs: f64 = a.iter().map(|x| x.len() as f64 / 16000.0).sum();
            eprintln!("  encode {} janelas ({secs:.0}s de áudio): {:.2}s", a.len(), t.elapsed().as_secs_f64());
            r
        }
        fn decode(&mut self, p: &[(Option<&str>, Option<&str>)]) -> anyhow::Result<Vec<super::whisper::WindowDecode>> {
            self.1 += 1;
            let t = Instant::now();
            let r = self.0.decode(p);
            if let Ok(v) = &r {
                let words: usize = v.iter().map(|d| d.words.len()).sum();
                eprintln!("  decode {} (prompt {:?}/{:?}): {:.2}s, {words} palavras", p.len(), p[0].0.map(|x| x.len()), p[0].1.map(|x| x.len()), t.elapsed().as_secs_f64());
            }
            r
        }
        fn recover(&mut self, e: &anyhow::Error) -> bool {
            self.0.recover(e)
        }
    }
    let mut b = Counting(super::worker::EngineRefiner::new(eng, Some("pt".into()), task), 0);
    let found = refine::refine_segments(segs, |_| false, wav, &mut b, None, |_| {}, cancel).unwrap();
    let n = b.1;
    (found, n)
}
