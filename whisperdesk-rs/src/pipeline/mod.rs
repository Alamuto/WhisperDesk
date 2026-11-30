//! Pipeline de transcrição resiliente (processo worker + journal SQLite).

pub const ENGINE_VERSION: &str = "2";

/// Mensagem de erro sentinela usada para propagar cancelamentos via `anyhow`.
pub const CANCELLED: &str = "__whisperdesk_cancelled__";

pub mod diarize;
pub mod document;
pub mod exporters;
pub mod features;
pub mod hallucination;
pub mod journal;
pub mod live_worker;
pub mod media;
pub mod models;
pub mod planner;
pub mod pyjson;
pub mod refine;
pub mod search;
pub mod segmenter;
pub mod service;
pub mod tokenizer;
pub mod types;
pub mod vocabulary;
pub mod vad;
pub mod whisper;
pub mod worker;

/// Caminho do onnxruntime.dll distribuído com o app (nunca o do System32, que é antigo).
pub fn ort_dylib_path() -> std::path::PathBuf {
    let name = format!("{}onnxruntime{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    if let Ok(p) = std::env::var("ORT_DYLIB_PATH") {
        if !p.is_empty() {
            return p.into();
        }
    }
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    for d in [exe_dir, Some(crate::paths::resource_dir())].into_iter().flatten() {
        let c = d.join(&name);
        if c.exists() {
            return c;
        }
    }
    name.into()
}

/// Cria uma sessão ONNX Runtime (CPU) com o número de threads dado.
pub fn ort_session(path: &std::path::Path, inter: usize, intra: usize) -> anyhow::Result<ort::session::Session> {
    let err = |x: String| anyhow::anyhow!("ONNX Runtime: {x}");
    let env = ort::init_from(ort_dylib_path())
        .map_err(|x| err(x.to_string()))?
        .build()
        .map_err(|x| err(x.to_string()))?;
    let b = ort::session::Session::builder(&env).map_err(|x| err(x.to_string()))?;
    let b = b.with_inter_threads(inter).map_err(|x| err(x.to_string()))?;
    let mut b = b.with_intra_threads(intra).map_err(|x| err(x.to_string()))?;
    b.commit_from_file(path).map_err(|x| err(format!("{} ({x})", path.display())))
}
#[cfg(test)]
mod refine_bench;
#[cfg(test)]
mod media_bench;
#[cfg(test)]
mod translate_bench;
#[cfg(test)]
mod cpu_bench;
