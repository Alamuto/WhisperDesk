//! Log simples em arquivo (com rotação por tamanho) + stderr, no formato do app Python.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

struct FileLogger {
    path: PathBuf,
    file: Mutex<Option<File>>,
    max_bytes: u64,
    backups: usize,
    stderr: bool,
}

impl FileLogger {
    fn rotate(&self, f: &mut Option<File>) {
        let size = f.as_ref().and_then(|x| x.metadata().ok()).map(|m| m.len()).unwrap_or(0);
        if self.max_bytes == 0 || size < self.max_bytes {
            return;
        }
        *f = None;
        for i in (1..self.backups).rev() {
            let a = self.path.with_extension(format!("log.{i}"));
            let b = self.path.with_extension(format!("log.{}", i + 1));
            let _ = fs::rename(a, b);
        }
        let _ = fs::rename(&self.path, self.path.with_extension("log.1"));
        *f = OpenOptions::new().create(true).append(true).open(&self.path).ok();
    }
}

impl log::Log for FileLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        // Ruído das dependências (gpui, wgpu, naga…) fica fora do log.
        let target = r.target();
        if !(target.starts_with("whisperdesk") || target.starts_with("WhisperDesk")) && r.level() > log::Level::Warn {
            return;
        }
        let line = format!(
            "{} {} {}: {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f"),
            r.level(),
            target,
            r.args()
        );
        let mut g = self.file.lock();
        self.rotate(&mut g);
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
        if self.stderr {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }
    fn flush(&self) {
        if let Some(f) = self.file.lock().as_mut() {
            let _ = f.flush();
        }
    }
}

fn install(path: &Path, max_bytes: u64, backups: usize, stderr: bool) {
    if let Some(p) = path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let file = OpenOptions::new().create(true).append(true).open(path).ok();
    let logger = FileLogger { path: path.to_path_buf(), file: Mutex::new(file), max_bytes, backups, stderr };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}

/// Log do worker: um arquivo por job, sem rotação; o stdout é reservado ao protocolo.
pub fn init_file(path: &Path) {
    install(path, 0, 0, false);
}

/// Log da interface: app.log com rotação (2 MB × 3) e cópia no stderr.
pub fn init_app() {
    install(&crate::paths::logs_dir().join("app.log"), 2_000_000, 3, true);
    log::info!(
        target: "whisperdesk",
        "WhisperDesk {} | Rust | {} {} | pid={}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::process::id()
    );
}

/// Registra pânicos em crash.log (equivalente ao excepthook do app Python).
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let text = format!("{info}\n{bt}");
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(crate::paths::logs_dir().join("crash.log")) {
            let _ = write!(f, "\n{}\n{}\n{}", "=".repeat(60), chrono::Local::now().to_rfc3339(), text);
        }
        log::error!(target: "crash", "Exceção não tratada:\n{text}");
        prev(info);
    }));
}
