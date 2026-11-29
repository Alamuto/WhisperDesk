//! Integração com o sistema: abrir pastas, revelar arquivos e fontes padrão — Windows, macOS e Linux.

use std::path::Path;
use std::process::{Command, Stdio};

fn spawn(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}

pub fn open_folder(path: &Path) -> bool {
    let _ = std::fs::create_dir_all(path);
    open_path(path)
}

/// Abre um arquivo/pasta/URL com o aplicativo padrão do sistema.
pub fn open_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if cfg!(windows) {
        spawn("explorer", &[&s])
    } else if cfg!(target_os = "macos") {
        spawn("open", &[&s])
    } else {
        spawn("xdg-open", &[&s])
    }
}

pub fn open_url(url: &str) -> bool {
    if cfg!(windows) {
        spawn("rundll32", &["url.dll,FileProtocolHandler", url])
    } else if cfg!(target_os = "macos") {
        spawn("open", &[url])
    } else {
        spawn("xdg-open", &[url])
    }
}

/// Abre o gerenciador de arquivos com o arquivo selecionado (ou a pasta, se não houver como selecionar).
pub fn reveal_file(path: &Path) -> bool {
    if cfg!(windows) {
        let p = path.to_string_lossy().replace('/', "\\");
        return Command::new("explorer").arg(format!("/select,{p}")).spawn().is_ok();
    }
    if cfg!(target_os = "macos") {
        return spawn("open", &["-R", &path.to_string_lossy()]);
    }
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let uri = format!("file://{}", abs.to_string_lossy());
    let ok = Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("array:string:{uri}"),
            "string:",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    ok || open_folder(path.parent().unwrap_or(path))
}

pub fn ui_font_family() -> &'static str {
    if cfg!(windows) {
        "Segoe UI"
    } else if cfg!(target_os = "macos") {
        ".SystemUIFont"
    } else {
        "Sans Serif"
    }
}

pub fn mono_families() -> &'static [&'static str] {
    if cfg!(windows) {
        &["Cascadia Mono", "Consolas", "Courier New"]
    } else if cfg!(target_os = "macos") {
        &["SF Mono", "Menlo", "Monaco", "Courier New"]
    } else {
        &["JetBrains Mono", "DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono", "Monospace"]
    }
}

pub fn mono_family() -> &'static str {
    mono_families()[0]
}
