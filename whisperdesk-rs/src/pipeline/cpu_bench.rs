//! Velocidade da transcrição (ignorado; rodar à mão). Na CPU por padrão; CB_GPU=1 prefere a GPU:
//!   $env:CB_WAV="...\a16k.wav"; $env:CB_MODEL="small"; $env:WD_CPU_THREADS="8"
//!   cargo test --release --bin WhisperDesk cpu_bench -- --ignored --nocapture
//! CB_VOCAB="termo, termo" passa um vocabulário; CB_FULL=1 imprime o texto inteiro.
//! Imprime o tempo de carga, o de transcrição e o fator de tempo real (áudio ÷ tempo).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Map, Value};

use super::worker::{cpu_threads, Emit, Engine};

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|s| !s.is_empty())
}

#[test]
#[ignore]
fn cpu_bench() {
    let wav = env("CB_WAV").expect("CB_WAV");
    let size = env("CB_MODEL").unwrap_or_else(|| "small".into());
    let compute = env("CB_COMPUTE").unwrap_or_else(|| "int8".into());
    let lang = env("CB_LANG").or(Some("pt".into()));
    let emit: Emit = Arc::new(|_k: &str, _v: Value| {});
    let mp = super::models::ensure_model(&size, &crate::paths::models_dir(), |_, _| {}, None).unwrap();
    let mut cfg = Map::new();
    cfg.insert("compute_type".into(), json!(compute));
    // CB_VOCAB: vocabulário do usuário (hotwords), para comparar o texto com e sem ele.
    if let Some(v) = env("CB_VOCAB") {
        cfg.insert(super::vocabulary::KEY.into(), json!(v));
    }
    let gpu = env("CB_GPU").is_some();
    let mut eng = Engine::new(mp, &size, &cfg, gpu, emit);
    let cancel = AtomicBool::new(false);
    let audio = super::planner::read_wav(std::path::Path::new(&wav), 0, i64::MAX).unwrap();
    let secs = audio.len() as f64 / 16_000.0;
    let t = Instant::now();
    let (segs, _info) = eng.transcribe(&audio, lang.as_deref(), "transcribe", None, &mut |_| {}, &cancel).unwrap();
    let el = t.elapsed().as_secs_f64();
    let text: String = segs.iter().map(|s| s.text.as_str()).collect();
    println!(
        "CPU_BENCH model={size} compute={compute} device={} threads={} audio={secs:.1}s total={el:.2}s rtf={:.2}x words={}",
        eng.step().device,
        cpu_threads(),
        secs / el,
        text.split_whitespace().count()
    );
    let limit = if env("CB_FULL").is_some() { usize::MAX } else { 300 };
    println!("TEXT {}", text.trim().chars().take(limit).collect::<String>());
    // CB_IDLE=segundos: fica parado depois da transcrição, com o modelo carregado, para medir de fora se as
    // threads do OpenMP continuam consumindo CPU.
    if let Some(idle) = env("CB_IDLE").and_then(|v| v.parse::<u64>().ok()) {
        println!("IDLE {idle}s");
        std::thread::sleep(std::time::Duration::from_secs(idle));
    }
}
