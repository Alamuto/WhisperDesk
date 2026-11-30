//! Verificação da tarefa "translate" (ignorado; rodar à mão):
//!   $env:TB_WAV="...\p00.wav"; $env:TB_MODEL="base"; $env:TB_LANG="pt"
//!   cargo test --release --features cuda --bin WhisperDesk translate_bench -- --ignored --nocapture

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::worker::{Emit, Engine};

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|s| !s.is_empty())
}

#[test]
#[ignore]
fn translate_bench() {
    let wav = env("TB_WAV").expect("TB_WAV");
    let size = env("TB_MODEL").unwrap_or_else(|| "base".into());
    let lang = env("TB_LANG");
    let gpu = env("TB_DEVICE").map(|d| d != "cpu").unwrap_or(true);
    let emit: Emit = Arc::new(|k: &str, v: Value| {
        if k == "log" || k == "engine" || k == "degraded" {
            eprintln!("[{k}] {v}");
        }
    });
    let mp = super::models::ensure_model(&size, &crate::paths::models_dir(), |_, _| {}, None).unwrap();
    let mut cfg = Map::new();
    cfg.insert("compute_type".into(), json!(if gpu { "float16" } else { "int8" }));
    let mut eng = Engine::new(mp, &size, &cfg, gpu, emit);
    let cancel = AtomicBool::new(false);
    let audio = super::planner::read_wav(std::path::Path::new(&wav), 0, i64::MAX).unwrap();
    for task in ["transcribe", "translate"] {
        let (segs, info) = eng.transcribe(&audio, lang.as_deref(), task, None, &mut |_| {}, &cancel).unwrap();
        let text: String = segs.iter().map(|s| s.text.as_str()).collect();
        println!("[{size} {task} lang={}] {}", info.language, text.trim());
    }
}
