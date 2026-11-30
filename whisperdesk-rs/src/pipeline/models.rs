//! Catálogo de modelos, estimativas de VRAM e download com progresso/retomada (Hugging Face).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, bail, Context, Result};

/// Ordem exibida na UI
pub const MODEL_LIST: &[&str] = &["tiny", "base", "small", "medium", "large-v3-turbo", "large-v2", "large-v3"];

pub fn download_mb(model: &str) -> u64 {
    match model {
        "tiny" => 75,
        "base" => 145,
        "small" => 484,
        "medium" => 1530,
        "large-v2" | "large-v3" => 3090,
        "large-v3-turbo" => 1620,
        _ => 1000,
    }
}

fn weights_fp16_mb(model: &str) -> i64 {
    match model {
        "tiny" => 80,
        "base" => 150,
        "small" => 500,
        "medium" => 1550,
        "large-v3-turbo" => 1650,
        _ => 3100,
    }
}

fn per_batch_item_mb(model: &str) -> i64 {
    match model {
        "tiny" => 20,
        "base" => 30,
        "small" => 60,
        "medium" => 120,
        "large-v3-turbo" => 110,
        _ => 180,
    }
}

const OVERHEAD_MB: i64 = 600;

/// Velocidade típica (x tempo real) numa GPU de 12 GB, fp16 batched — só para orientação na UI.
pub fn speed_estimate(model: &str) -> f64 {
    match model {
        "tiny" => 120.0,
        "base" => 90.0,
        "small" => 50.0,
        "medium" => 25.0,
        "large-v3-turbo" => 40.0,
        _ => 14.0,
    }
}

/// Modelos que não suportam a tarefa "translate" (o turbo foi treinado sem dados de tradução: devolve o
/// texto no idioma original, às vezes truncado).
pub const NO_TRANSLATE: &[&str] = &["large-v3-turbo"];

/// Modelo que faz a tradução para inglês quando o escolhido não traduz. Na GPU, o large-v3 (a melhor
/// tradução medida); na CPU, o medium, cerca de 1,6× mais rápido que o large-v3 e ainda aceitável.
pub fn translation_model(model: &str, gpu: bool) -> &str {
    if !NO_TRANSLATE.contains(&model) {
        model
    } else if gpu {
        "large-v3"
    } else {
        "medium"
    }
}

const REQUIRED_FILES: &[&str] = &["model.bin", "config.json", "tokenizer.json"];

pub fn estimate_vram_mb(model: &str, compute_type: &str, batch: i64) -> i64 {
    let mut w = weights_fp16_mb(model);
    if compute_type.starts_with("int8") {
        w = w / 2 + 100;
    }
    w + batch.max(1) * per_batch_item_mb(model) + OVERHEAD_MB
}

pub fn repo_id(size: &str) -> String {
    match size {
        "large-v3-turbo" | "turbo" => "mobiuslabsgmbh/faster-whisper-large-v3-turbo".into(),
        "large" => "Systran/faster-whisper-large-v3".into(),
        s if s.contains('/') => s.into(),
        s => format!("Systran/faster-whisper-{s}"),
    }
}

pub fn model_dir(models_root: &Path, size: &str) -> PathBuf {
    models_root.join(size)
}

fn has_required(d: &Path) -> bool {
    REQUIRED_FILES.iter().all(|f| d.join(f).is_file())
}

pub fn is_model_ready(models_root: &Path, size: &str) -> bool {
    let d = model_dir(models_root, size);
    d.join(".complete").is_file() && has_required(&d)
}

/// Modelo já baixado pela versão antiga no cache padrão do Hugging Face.
fn legacy_cached(size: &str) -> Option<PathBuf> {
    let base = std::env::var_os("HF_HUB_CACHE")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HF_HOME").map(|h| PathBuf::from(h).join("hub")))
        .or_else(|| dirs::home_dir().map(|h| h.join(".cache").join("huggingface").join("hub")))?;
    let d = base.join(format!("models--{}", repo_id(size).replace('/', "--"))).join("snapshots");
    for e in std::fs::read_dir(d).ok()?.flatten() {
        let p = e.path();
        if has_required(&p) {
            return Some(p);
        }
    }
    None
}

pub fn local_model_path(models_root: &Path, size: &str) -> Option<PathBuf> {
    if is_model_ready(models_root, size) {
        return Some(model_dir(models_root, size));
    }
    legacy_cached(size)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(20))
        .timeout_read(std::time::Duration::from_secs(60))
        .user_agent("WhisperDesk")
        .build()
}

fn wanted(name: &str) -> bool {
    matches!(name, "config.json" | "preprocessor_config.json" | "model.bin" | "tokenizer.json") || name.starts_with("vocabulary.")
}

fn list_files(ag: &ureq::Agent, repo: &str) -> Result<Vec<String>> {
    let v: serde_json::Value = ag.get(&format!("https://huggingface.co/api/models/{repo}")).call()?.into_json()?;
    let files = v["siblings"]
        .as_array()
        .ok_or_else(|| anyhow!("resposta inesperada do Hugging Face"))?
        .iter()
        .filter_map(|s| s["rfilename"].as_str())
        .filter(|n| wanted(n))
        .map(String::from)
        .collect();
    Ok(files)
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(path) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                total += if m.is_dir() { dir_size(&e.path()) } else { m.len() };
            }
        }
    }
    total
}

/// Retorna o caminho local do modelo, baixando (com retomada) se necessário.
pub fn ensure_model(
    size: &str,
    models_root: &Path,
    mut on_progress: impl FnMut(u64, u64),
    cancel: Option<&AtomicBool>,
) -> Result<PathBuf> {
    if let Some(p) = local_model_path(models_root, size) {
        return Ok(p);
    }
    let target = model_dir(models_root, size);
    std::fs::create_dir_all(&target)?;
    let expected = download_mb(size) << 20;
    let res: Result<()> = (|| {
        let ag = agent();
        let repo = repo_id(size);
        let files = list_files(&ag, &repo)?;
        let mut last = std::time::Instant::now();
        for name in files {
            let dst = target.join(&name);
            if dst.is_file() {
                continue;
            }
            let part = target.join(format!("{name}.incomplete"));
            let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            let url = format!("https://huggingface.co/{repo}/resolve/main/{name}");
            let mut req = ag.get(&url);
            if have > 0 {
                req = req.set("Range", &format!("bytes={have}-"));
            }
            let resp = match req.call() {
                Ok(r) => r,
                Err(ureq::Error::Status(416, _)) => {
                    std::fs::rename(&part, &dst)?;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let append = have > 0 && resp.status() == 206;
            let mut f = std::fs::OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(&part)?;
            let mut rd = resp.into_reader();
            let mut buf = vec![0u8; 1 << 16];
            loop {
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    bail!("download cancelado");
                }
                let n = rd.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n])?;
                if last.elapsed().as_millis() >= 500 {
                    last = std::time::Instant::now();
                    on_progress(dir_size(&target).min(expected), expected);
                }
            }
            f.flush()?;
            drop(f);
            std::fs::rename(&part, &dst)?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        if e.to_string().contains("cancelado") {
            return Err(e);
        }
        return Err(anyhow!(
            "Falha ao baixar o modelo '{size}'. Verifique a conexão com a internet (huggingface.co). Detalhe: {e}"
        ));
    }
    if !has_required(&target) {
        bail!("Download do modelo '{size}' incompleto em {}.", target.display());
    }
    std::fs::write(target.join(".complete"), chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string())
        .context("marcador .complete")?;
    on_progress(expected, expected);
    Ok(target)
}
