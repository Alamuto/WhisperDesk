//! Relatório de diagnóstico ("Copiar diagnóstico" no menu ⋯): versão, sistema, CPU, GPU, modelos, a
//! configuração que afeta a transcrição, o último trabalho com falha e o fim do log, para colar num issue.
//!
//! Nada de conteúdo do usuário: sem nomes de arquivo, sem texto transcrito, sem o vocabulário (só a
//! contagem de termos), e a pasta do usuário vira `%USERPROFILE%` em todos os caminhos e mensagens.

use std::path::Path;

use serde_json::{Map, Value};

use crate::pipeline::{models, service, vocabulary};

/// Linhas finais do app.log no relatório.
const LOG_TAIL: usize = 40;
/// Chaves da configuração que entram no relatório.
const CONFIG_KEYS: &[&str] =
    &["model_size", "device", "compute_type", "language", "task", "vad_filter", "beam_size", "refine", "diarize", "ui_language"];

/// Troca a pasta do usuário por `%USERPROFILE%` (com barras normais ou invertidas, sem diferenciar maiúsculas).
pub fn scrub(text: &str, home: &str) -> String {
    let home = home.trim_end_matches(['\\', '/']);
    if home.len() < 3 {
        return text.to_string();
    }
    let mut out = text.to_string();
    for variant in [home.to_string(), home.replace('\\', "/"), home.replace('/', "\\")] {
        out = replace_ci(&out, &variant, "%USERPROFILE%");
    }
    out
}

fn replace_ci(text: &str, needle: &str, with: &str) -> String {
    let lower = text.to_lowercase();
    let n = needle.to_lowercase();
    // to_lowercase pode mudar o tamanho em bytes de alguns caracteres; nesse caso, só a troca exata
    if lower.len() != text.len() || n.len() != needle.len() {
        return text.replace(needle, with);
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(pos) = lower[i..].find(&n) {
        let end = i + pos + n.len();
        // "C:\Users\Maria" não pode pegar o começo de "C:\Users\Mariana"
        let continues = text[end..].chars().next().map(|c| c.is_alphanumeric()).unwrap_or(false);
        out.push_str(&text[i..i + pos]);
        out.push_str(if continues { &text[i + pos..end] } else { with });
        i = end;
    }
    out.push_str(&text[i..]);
    out
}

/// Extensões de mídia e de documentos exportados: o nome de um arquivo assim (numa mensagem de erro, por
/// exemplo) é do usuário e some do relatório; fica só a extensão, que ajuda a diagnosticar.
const USER_FILE_EXT: &str =
    "mp3|wav|m4a|aac|flac|ogg|opus|wma|aiff?|amr|mp4|m4v|mkv|mov|avi|wmv|webm|flv|mpe?g|ts|mts|3gp|srt|vtt|txt|md|docx|csv";

/// Troca o nome de arquivos de mídia/documentos por `<arquivo>`, mantendo a pasta e a extensão.
pub fn redact_files(text: &str) -> String {
    static RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(&format!(r#"(?i)([\\/"'])[^\\/\r\n"'<>|*?]+?\.({USER_FILE_EXT})\b"#)).unwrap()
    });
    RE.replace_all(text, "${1}<arquivo>.${2}").into_owned()
}

/// As últimas `n` linhas de um texto.
pub fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Resumo da configuração: só as chaves relevantes e a contagem de termos do vocabulário.
pub fn config_summary(cfg: &Map<String, Value>) -> String {
    let mut parts: Vec<String> = CONFIG_KEYS
        .iter()
        .filter_map(|k| cfg.get(*k).map(|v| format!("{k}={}", v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))))
        .collect();
    let n = cfg.get(vocabulary::KEY).and_then(|v| v.as_str()).map(|t| vocabulary::terms(t).len()).unwrap_or(0);
    parts.push(format!("vocabulary={n} termos"));
    parts.join(", ")
}

fn models_installed(dir: &Path) -> String {
    let ready: Vec<&str> = models::MODEL_LIST.iter().copied().filter(|m| models::is_model_ready(dir, m)).collect();
    if ready.is_empty() {
        "nenhum".into()
    } else {
        ready.join(", ")
    }
}

#[cfg(windows)]
fn reg_string(path: &str, name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (p, n) = (wide(path), wide(name));
    let mut buf = vec![0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, p.as_ptr(), n.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size)
    };
    if rc != 0 {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]).trim().to_string())
}

fn os_description() -> String {
    #[cfg(windows)]
    {
        let k = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let name = reg_string(k, "ProductName").unwrap_or_else(|| "Windows".into());
        let disp = reg_string(k, "DisplayVersion").unwrap_or_default();
        let build = reg_string(k, "CurrentBuildNumber").unwrap_or_default();
        let name = windows_name(&name, &build);
        format!("{name} {disp} (build {build}) {}", std::env::consts::ARCH).split_whitespace().collect::<Vec<_>>().join(" ")
    }
    #[cfg(not(windows))]
    {
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
    }
}

/// O registro do Windows 11 ainda diz "Windows 10" no ProductName; o build (22000 em diante) desfaz a dúvida.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_name(product: &str, build: &str) -> String {
    if build.parse::<u32>().map(|b| b >= 22000).unwrap_or(false) {
        product.replacen("Windows 10", "Windows 11", 1)
    } else {
        product.to_string()
    }
}

pub(crate) fn cpu_name() -> String {
    #[cfg(windows)]
    {
        reg_string(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString").unwrap_or_else(|| "?".into())
    }
    #[cfg(not(windows))]
    {
        "?".into()
    }
}

pub(crate) fn ram_gb() -> Option<f64> {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut m) != 0).then(|| m.ullTotalPhys as f64 / 1_073_741_824.0)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// O relatório completo, já sem a pasta do usuário.
pub fn report() -> String {
    use crate::app_core::gpu_monitor as gpu;
    let mut r = Vec::new();
    r.push(format!("WhisperDesk {} (Rust)", env!("CARGO_PKG_VERSION")));
    r.push(format!("Sistema: {}", os_description()));
    r.push(format!(
        "CPU: {} | {} núcleos físicos, {} lógicos | {} threads na transcrição{}",
        cpu_name(),
        num_cpus::get_physical(),
        num_cpus::get(),
        crate::pipeline::worker::cpu_threads(),
        ram_gb().map(|g| format!(" | RAM {g:.0} GB")).unwrap_or_default()
    ));
    let vram = gpu::get_gpu_info().map(|i| format!(", {:.1} de {:.1} GB em uso", i.used_mb / 1024.0, i.total_mb / 1024.0)).unwrap_or_default();
    r.push(format!(
        "GPU: {}{vram} | driver {} | CUDA {}{}",
        gpu::get_gpu_name(),
        gpu::driver_version().unwrap_or_else(|| "—".into()),
        if gpu::is_cuda_available() { "disponível" } else { "indisponível" },
        if gpu::gpu_pack_needed() { " (pacote GPU não instalado)" } else { "" }
    ));
    r.push(format!("Build: {}", if cfg!(feature = "cuda") { "CPU + CUDA" } else { "só CPU" }));
    r.push(format!("Áudio: {}", crate::pipeline::media::backend_version()));
    r.push(format!("Modelos: {}", models_installed(&crate::paths::models_dir())));
    r.push(format!("Configuração: {}", config_summary(&crate::config::load())));
    r.push(format!("Dados: {}", crate::paths::local_dir().display()));
    let failed = service::history(20).into_iter().find(|j| j.state == "FAILED");
    if let Some(j) = failed {
        let cfg: Map<String, Value> = serde_json::from_str(&j.config_json).unwrap_or_default();
        let err = j.error.as_deref().unwrap_or("");
        r.push(String::new());
        r.push(format!("Última falha ({}): {}", config_summary(&cfg), tail(err, 12)));
    }
    let log = std::fs::read_to_string(crate::paths::logs_dir().join("app.log")).unwrap_or_default();
    if !log.is_empty() {
        r.push(String::new());
        r.push(format!("Fim do app.log:\n{}", tail(&log, LOG_TAIL)));
    }
    let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    redact_files(&scrub(&r.join("\n"), &home))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scrubs_home_in_any_form() {
        let home = r"C:\Users\Maria";
        let t = r"falhou em C:\Users\Maria\Videos\a.mp4 e c:/users/maria/AppData; C:\Users\Mariana fica";
        let s = scrub(t, home);
        assert!(!s.to_lowercase().contains("maria\\") && !s.to_lowercase().contains("maria/"), "{s}");
        assert!(s.contains(r"%USERPROFILE%\Videos\a.mp4"));
        assert!(s.contains("%USERPROFILE%/AppData"));
        assert!(s.contains(r"C:\Users\Mariana fica"), "{s}");
        assert_eq!(scrub("x", ""), "x");
    }

    #[test]
    fn redacts_user_file_names() {
        let t = r#"Falha ao abrir %USERPROFILE%\Videos\Entrevista com João (final).mp4: formato; "reunião.M4A" e /tmp/a b.srt"#;
        let s = redact_files(t);
        assert_eq!(s, r#"Falha ao abrir %USERPROFILE%\Videos\<arquivo>.mp4: formato; "<arquivo>.M4A" e /tmp/<arquivo>.srt"#);
        // arquivos do próprio app ficam
        let t = r"FFmpeg externo: %USERPROFILE%\Links\ffmpeg.exe; logs\app.log; config.json; v2.2.5";
        assert_eq!(redact_files(t), t);
    }

    #[test]
    fn windows_11_from_build() {
        assert_eq!(windows_name("Windows 10 Pro", "26300"), "Windows 11 Pro");
        assert_eq!(windows_name("Windows 10 Pro", "19045"), "Windows 10 Pro");
        assert_eq!(windows_name("Windows 10 Home", ""), "Windows 10 Home");
    }

    #[test]
    fn tail_keeps_last_lines() {
        assert_eq!(tail("a\nb\nc\nd", 2), "c\nd");
        assert_eq!(tail("a", 5), "a");
        assert_eq!(tail("", 3), "");
    }

    #[test]
    fn config_summary_hides_vocabulary_text() {
        let cfg = json!({"model_size": "base", "device": "cpu", "refine": true, "vocabulary": "Segredo, Projeto X", "window_width": 1}).as_object().unwrap().clone();
        let s = config_summary(&cfg);
        assert!(s.contains("model_size=base") && s.contains("refine=true") && s.contains("vocabulary=2 termos"), "{s}");
        assert!(!s.contains("Segredo") && !s.contains("window_width"));
    }

    /// Imprime o relatório desta máquina (rodar à mão, para conferir o conteúdo).
    #[test]
    #[ignore]
    fn print_report() {
        println!("{}", report());
    }
}
