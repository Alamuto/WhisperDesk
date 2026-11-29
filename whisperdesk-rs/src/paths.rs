//! Diretórios de dados por usuário (sem exigir privilégios de administrador).
//!
//! - Configuração (pequena, itinerante):   %APPDATA%\WhisperDesk\config.json
//! - Dados volumosos (máquina local):       %LOCALAPPDATA%\WhisperDesk\{jobs,models,logs,gpu}
//! - macOS: ~/Library/Application Support/WhisperDesk · Linux: $XDG_CONFIG_HOME e $XDG_DATA_HOME
//!
//! `WHISPERDESK_HOME` sobrescreve ambos (testes / modo portátil).

use std::path::PathBuf;

pub const APP_NAME: &str = "WhisperDesk";

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn legacy_dir() -> PathBuf {
    home().join(".whisperdesk")
}

fn override_dir() -> Option<PathBuf> {
    std::env::var_os("WHISPERDESK_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub fn roaming_dir() -> PathBuf {
    if let Some(o) = override_dir() {
        return o;
    }
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home().join("AppData").join("Roaming"));
        return base.join(APP_NAME);
    }
    if cfg!(target_os = "macos") {
        return home().join("Library").join("Application Support").join(APP_NAME);
    }
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join(APP_NAME)
}

pub fn local_dir() -> PathBuf {
    if let Some(o) = override_dir() {
        return o;
    }
    if cfg!(windows) {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home().join("AppData").join("Local"));
        return base.join(APP_NAME);
    }
    if cfg!(target_os = "macos") {
        return home().join("Library").join("Application Support").join(APP_NAME);
    }
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local").join("share")).join(APP_NAME)
}

fn mk(p: PathBuf) -> PathBuf {
    let _ = std::fs::create_dir_all(&p);
    p
}

pub fn config_path() -> PathBuf {
    mk(roaming_dir()).join("config.json")
}

pub fn jobs_dir() -> PathBuf {
    mk(local_dir().join("jobs"))
}

pub fn journal_path() -> PathBuf {
    jobs_dir().join("journal.db")
}

pub fn models_dir() -> PathBuf {
    mk(local_dir().join("models"))
}

pub fn logs_dir() -> PathBuf {
    mk(local_dir().join("logs"))
}

/// Raiz dos recursos empacotados (assets, bin, cuda): a pasta do executável, ou a raiz do crate em
/// desenvolvimento.
pub fn resource_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("assets").is_dir() {
                return dir.to_path_buf();
            }
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Copia a configuração de ~/.whisperdesk (versões antigas). Idempotente; nunca apaga o legado.
pub fn migrate_legacy() -> Vec<String> {
    let mut notes = Vec::new();
    let legacy = legacy_dir();
    if !legacy.is_dir() {
        return notes;
    }
    let old_cfg = legacy.join("config.json");
    let new_cfg = roaming_dir().join("config.json");
    if old_cfg.is_file() && !new_cfg.exists() {
        let _ = std::fs::create_dir_all(roaming_dir());
        match std::fs::copy(&old_cfg, &new_cfg) {
            Ok(_) => notes.push(format!("config migrada de {}", old_cfg.display())),
            Err(e) => notes.push(format!("falha ao migrar config: {e}")),
        }
    }
    notes
}
