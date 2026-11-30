//! Linha de comando: `WhisperDesk.exe --transcribe <arquivo> [opções]`.
//!
//! Usa o mesmo caminho da interface (job no journal, retomável, mesma configuração salva) e roda a
//! transcrição neste processo, com o progresso no stderr. No Windows, o executável principal não tem
//! console; o `whisperdesk-cli.exe` ao lado dele abre este modo com a saída no terminal e repassa o Ctrl+C.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use crate::config as app_config;
use crate::pipeline::exporters::{SubtitleLayout, EXPORT_FORMATS};
use crate::pipeline::worker::Emit;
use crate::pipeline::{media, service, vocabulary};
use crate::tr;
use crate::utils::i18n::tr;

/// Códigos de saída.
pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILED: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_PAUSED: i32 = 3;

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub input: String,
    pub out: Option<String>,
    pub formats: Vec<String>,
    /// Chaves da configuração que a linha de comando substitui.
    pub overrides: Map<String, Value>,
    pub stream: Option<i64>,
    pub force: bool,
    pub help: bool,
}

fn format_known(f: &str) -> bool {
    EXPORT_FORMATS.iter().any(|(k, _, _)| *k == f)
}

fn format_ext(f: &str) -> &'static str {
    EXPORT_FORMATS.iter().find(|(k, _, _)| *k == f).map(|(_, _, e)| *e).unwrap_or(".txt")
}

/// Formato deduzido da extensão do arquivo de saída (`.txt` vira texto simples).
fn format_from_ext(path: &str) -> Option<String> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    EXPORT_FORMATS.iter().find(|(_, _, e)| e.trim_start_matches('.') == ext).map(|(k, _, _)| k.to_string())
}

/// Lê os argumentos depois de `--transcribe`. Erros voltam como mensagem para o usuário.
pub fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = argv.iter().peekable();
    let value = |it: &mut std::iter::Peekable<std::slice::Iter<String>>, name: &str| -> Result<String, String> {
        it.next().filter(|v| !v.starts_with("--")).cloned().ok_or_else(|| tr!("cli_missing_value", option = name))
    };
    let set = |a: &mut Args, k: &str, v: Value| {
        a.overrides.insert(k.into(), v);
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--transcribe" => {}
            "-h" | "--help" => a.help = true,
            "-o" | "--out" => a.out = Some(value(&mut it, "--out")?),
            "-f" | "--format" => {
                for f in value(&mut it, "--format")?.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
                    if !format_known(&f) {
                        return Err(tr!("cli_bad_format", format = f, known = known_formats()));
                    }
                    if !a.formats.contains(&f) {
                        a.formats.push(f);
                    }
                }
            }
            "-m" | "--model" => {
                let m = value(&mut it, "--model")?;
                let m = if m == "turbo" { "large-v3-turbo".to_string() } else { m };
                if !crate::pipeline::models::MODEL_LIST.contains(&m.as_str()) {
                    return Err(tr!("cli_bad_value", option = "--model", value = m, known = crate::pipeline::models::MODEL_LIST.join(", ")));
                }
                set(&mut a, "model_size", json!(m));
            }
            "-l" | "--language" => {
                let l = value(&mut it, "--language")?.to_ascii_lowercase();
                set(&mut a, "language", if l == "auto" { Value::Null } else { json!(l) });
            }
            "--translate" => set(&mut a, "task", json!("translate")),
            "--device" => {
                let d = value(&mut it, "--device")?.to_ascii_lowercase();
                let d = if d == "gpu" { "cuda".to_string() } else { d };
                if d != "cpu" && d != "cuda" {
                    return Err(tr!("cli_bad_value", option = "--device", value = d, known = "cpu, cuda"));
                }
                set(&mut a, "device", json!(d));
            }
            "--vocabulary" => {
                let v: String = value(&mut it, "--vocabulary")?.chars().take(vocabulary::MAX_CHARS).collect();
                set(&mut a, vocabulary::KEY, json!(v));
            }
            "--diarize" => set(&mut a, "diarize", json!(true)),
            "--no-diarize" => set(&mut a, "diarize", json!(false)),
            "--refine" => set(&mut a, "refine", json!(true)),
            "--no-refine" => set(&mut a, "refine", json!(false)),
            "--stream" => {
                let s = value(&mut it, "--stream")?;
                a.stream = Some(s.parse().map_err(|_| tr!("cli_bad_value", option = "--stream", value = s, known = "0, 1, 2…"))?);
            }
            "--max-line" => {
                let v = value(&mut it, "--max-line")?;
                let r = SubtitleLayout::LINE_RANGE;
                let n = v.parse::<usize>().ok().filter(|n| r.contains(n));
                let n = n.ok_or_else(|| tr!("cli_bad_value", option = "--max-line", value = v, known = format!("{}–{}", r.start(), r.end())))?;
                set(&mut a, SubtitleLayout::KEY_MAX_LINE, json!(n));
            }
            "--lines" => {
                let v = value(&mut it, "--lines")?;
                let n = v.parse::<usize>().ok().filter(|n| (1..=2).contains(n));
                let n = n.ok_or_else(|| tr!("cli_bad_value", option = "--lines", value = v, known = "1, 2"))?;
                set(&mut a, SubtitleLayout::KEY_LINES, json!(n));
            }
            "--force" => a.force = true,
            other if other.starts_with('-') => return Err(tr!("cli_unknown_option", option = other)),
            other if a.input.is_empty() => a.input = other.to_string(),
            other => return Err(tr!("cli_unknown_option", option = other)),
        }
    }
    if a.help {
        return Ok(a);
    }
    if a.input.is_empty() {
        return Err(tr("cli_no_input"));
    }
    if a.formats.is_empty() {
        a.formats.push(a.out.as_deref().and_then(format_from_ext).unwrap_or_else(|| "txt".into()));
    }
    Ok(a)
}

fn known_formats() -> String {
    EXPORT_FORMATS.iter().map(|(k, _, _)| *k).collect::<Vec<_>>().join(", ")
}

/// Para onde vai cada formato. Sem `--out`, ao lado do arquivo de origem; `--out` pode ser uma pasta
/// (existente ou terminada em barra) ou, com um único formato, o próprio arquivo.
pub fn output_paths(input: &Path, out: Option<&str>, formats: &[String]) -> Result<Vec<(String, PathBuf)>, String> {
    let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "transcricao".into());
    let in_dir = |dir: &Path| -> Vec<(String, PathBuf)> {
        let mut seen: Vec<PathBuf> = Vec::new();
        formats
            .iter()
            .map(|f| {
                // dois formatos com a mesma extensão (txt e txt_ts) não podem gravar no mesmo arquivo
                let mut p = dir.join(format!("{stem}{}", format_ext(f)));
                if seen.contains(&p) {
                    p = dir.join(format!("{stem}.{f}{}", format_ext(f)));
                }
                seen.push(p.clone());
                (f.clone(), p)
            })
            .collect()
    };
    match out {
        None => Ok(in_dir(input.parent().unwrap_or(Path::new(".")))),
        Some(o) if o.ends_with('/') || o.ends_with('\\') || Path::new(o).is_dir() => Ok(in_dir(Path::new(o))),
        Some(o) if formats.len() == 1 => Ok(vec![(formats[0].clone(), PathBuf::from(o))]),
        Some(_) => Err(tr("cli_out_needs_dir")),
    }
}

/// Configuração do job: a salva pela interface, com o que veio na linha de comando por cima.
pub fn job_config(saved: Map<String, Value>, overrides: &Map<String, Value>, cuda_available: bool) -> Map<String, Value> {
    let mut cfg = saved;
    for (k, v) in overrides {
        cfg.insert(k.clone(), v.clone());
    }
    service::fix_job_config(&mut cfg, cuda_available);
    cfg
}

fn usage() -> String {
    tr!("cli_usage", formats = known_formats(), models = crate::pipeline::models::MODEL_LIST.join(", "))
}

/// Progresso no stderr: no terminal, uma linha que se reescreve; redirecionado, uma linha por etapa e a
/// cada 10%.
struct Progress {
    tty: bool,
    stage: String,
    last_pct: i64,
    width: usize,
}

impl Progress {
    fn stage(&mut self, key: &str) {
        let label = tr(key);
        if label == self.stage {
            return;
        }
        self.finish_line();
        self.stage = label;
        self.last_pct = -1;
        if !self.tty {
            eprintln!("{}", self.stage);
        }
    }

    fn update(&mut self, frac: f64, extra: &str) {
        let pct = (frac.clamp(0.0, 1.0) * 100.0).floor() as i64;
        if self.tty {
            let line = format!("{} {pct:>3}%{extra}", self.stage);
            let pad = self.width.saturating_sub(line.chars().count());
            self.width = line.chars().count();
            eprint!("\r{line}{}", " ".repeat(pad));
            let _ = std::io::stderr().flush();
        } else if pct / 10 > self.last_pct / 10 || self.last_pct < 0 {
            eprintln!("{} {pct}%{extra}", self.stage);
        }
        self.last_pct = pct;
    }

    fn message(&mut self, text: &str) {
        self.finish_line();
        eprintln!("{text}");
    }

    fn finish_line(&mut self) {
        if self.tty && self.width > 0 {
            eprintln!();
            self.width = 0;
        }
    }
}

#[derive(Default)]
struct Outcome {
    done: bool,
    paused: bool,
    error: Option<String>,
}

fn emitter(progress: Arc<Mutex<Progress>>, outcome: Arc<Mutex<Outcome>>) -> Emit {
    Arc::new(move |kind: &str, p: Value| {
        let mut pr = progress.lock();
        let f = |k: &str| p.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
        match kind {
            "state" => match p.as_str().unwrap_or("") {
                "EXTRACTING" => pr.stage("cli_stage_extract"),
                "PLANNING" => pr.stage("cli_stage_plan"),
                "LOADING_MODEL" => pr.stage("cli_stage_model"),
                // o worker anuncia TRANSCRIBING antes de carregar o modelo: a etapa aparece com o progresso
                "REFINING" => pr.stage("cli_stage_refine"),
                "DIARIZING" => pr.stage("cli_stage_diarize"),
                _ => {}
            },
            "extract_progress" | "plan_progress" | "refine_progress" | "diarize_progress" => pr.update(p.as_f64().unwrap_or(0.0), ""),
            "download_progress" => {
                pr.stage("cli_stage_download");
                let total = f("total");
                if total > 0.0 {
                    pr.update(f("done") / total, &format!(" ({:.0}/{:.0} MB)", f("done") / 1e6, total / 1e6));
                }
            }
            "progress" | "chunk_done" => {
                pr.stage("cli_stage_transcribe");
                let rtf = f("rtf");
                let extra = if rtf > 0.0 { format!(" ({rtf:.1}x)") } else { String::new() };
                pr.update(f("fraction"), &extra);
            }
            "language" => {
                if let Some(code) = p.get("code").and_then(|v| v.as_str()) {
                    pr.message(&tr!("cli_language", code = code));
                }
            }
            "warning" => pr.message(&format!("! {}", p.as_str().unwrap_or(&p.to_string()))),
            "error" => {
                let m = p.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string();
                outcome.lock().error = Some(m);
            }
            "paused" => outcome.lock().paused = true,
            "done" => outcome.lock().done = true,
            _ => {}
        }
    })
}

/// Ponto de entrada de `--transcribe`. Retorna o código de saída.
pub fn main(argv: &[String]) -> i32 {
    attach_parent_console();
    crate::utils::i18n::init_i18n();
    let args = match parse(argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n\n{}", usage());
            return EXIT_USAGE;
        }
    };
    if args.help {
        println!("{}", usage());
        return EXIT_OK;
    }
    if let Err(e) = output_paths(Path::new(&args.input), args.out.as_deref(), &args.formats) {
        eprintln!("{e}");
        return EXIT_USAGE;
    }
    crate::runtime::prepare();
    crate::logging::init_file(&crate::paths::logs_dir().join("cli.log"));
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{}", tr!("cli_error", message = e));
            EXIT_FAILED
        }
    }
}

fn run(args: &Args) -> anyhow::Result<i32> {
    let input = std::path::absolute(&args.input)?;
    if !input.is_file() {
        anyhow::bail!(tr!("cli_not_found", path = input.display()));
    }
    let outputs = output_paths(&input, args.out.as_deref(), &args.formats).map_err(anyhow::Error::msg)?;
    let src = input.to_string_lossy().into_owned();
    let info = media::probe(&src)?;
    let stream = match args.stream {
        Some(s) if info.audio_streams.iter().any(|a| a.index == s) => s,
        Some(s) => anyhow::bail!(tr!("cli_bad_value", option = "--stream", value = s, known =
            info.audio_streams.iter().map(|a| a.index.to_string()).collect::<Vec<_>>().join(", "))),
        None => info.default_stream().index,
    };
    let cfg = job_config(app_config::load(), &args.overrides, crate::app_core::gpu_monitor::is_cuda_available());
    let (jid, state) = service::create_or_resume_job(&src, &cfg, stream, Some(info.duration))?;
    let flag = |k: &str| cfg.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    let pending_stage = (flag("diarize") && !service::is_diarized(&jid)) || (flag("refine") && !service::is_refined(&jid));
    if state == "DONE" && args.force {
        service::journal().reset_for_rerun(&jid)?;
    }
    let skip = state == "DONE" && !args.force && !pending_stage;
    if skip {
        eprintln!("{}", tr("cli_already_done"));
    } else {
        let tty = std::io::stderr().is_terminal();
        let progress = Arc::new(Mutex::new(Progress { tty, stage: String::new(), last_pct: -1, width: 0 }));
        let outcome = Arc::new(Mutex::new(Outcome::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        watch_cancel(cancel.clone());
        let emit = emitter(progress.clone(), outcome.clone());
        crate::pipeline::worker::run_job(&jid, &crate::paths::journal_path(), &crate::paths::models_dir(), emit, &cancel);
        progress.lock().finish_line();
        let o = outcome.lock();
        if let Some(e) = &o.error {
            anyhow::bail!(e.clone());
        }
        if o.paused || !o.done {
            eprintln!("{}", tr("cli_paused"));
            return Ok(EXIT_PAUSED);
        }
    }
    let layout = SubtitleLayout::from_config(&cfg);
    for (fmt, path) in &outputs {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        service::export(&jid, fmt, path, None, layout)?;
        println!("{}", path.display());
    }
    Ok(EXIT_OK)
}

/// Variável que o `whisperdesk-cli` define: o stdin é o canal dele, e o fim do canal (o terminal fechou)
/// também pausa.
pub const LAUNCHER_ENV: &str = "WHISPERDESK_CLI_LAUNCHER";

/// Uma linha "cancel" no stdin pausa o job (é o que o `whisperdesk-cli` manda no Ctrl+C). Chamado direto,
/// o fim do stdin não cancela: num script, o stdin pode nem existir.
fn watch_cancel(cancel: Arc<AtomicBool>) {
    let eof_cancels = std::env::var_os(LAUNCHER_ENV).is_some();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(l) if l.trim() == "cancel" => cancel.store(true, Ordering::Relaxed),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        if eof_cancels {
            cancel.store(true, Ordering::Relaxed);
        }
    });
}

/// Chamado direto de um terminal, o executável sem console ainda pode escrever nele.
fn attach_parent_console() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE};
        let h = GetStdHandle(STD_ERROR_HANDLE);
        if h.is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_options() {
        let a = parse(&argv(&["--transcribe", "a.mp4", "-f", "srt, docx,srt", "--model", "turbo", "-l", "auto", "--vocabulary", "X, Y", "--no-refine", "--force"])).unwrap();
        assert_eq!(a.input, "a.mp4");
        assert_eq!(a.formats, vec!["srt", "docx"]);
        assert_eq!(a.overrides["model_size"], json!("large-v3-turbo"));
        assert_eq!(a.overrides["language"], Value::Null);
        assert_eq!(a.overrides["vocabulary"], json!("X, Y"));
        assert_eq!(a.overrides["refine"], json!(false));
        assert!(a.force);
    }

    #[test]
    fn format_comes_from_out_extension() {
        let a = parse(&argv(&["--transcribe", "a.wav", "--out", "x/ata.DOCX"])).unwrap();
        assert_eq!(a.formats, vec!["docx"]);
        let a = parse(&argv(&["--transcribe", "a.wav", "--out", "x/sem_ext"])).unwrap();
        assert_eq!(a.formats, vec!["txt"]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse(&argv(&["--transcribe"])).is_err());
        assert!(parse(&argv(&["--transcribe", "a.wav", "-f", "pdf"])).is_err());
        assert!(parse(&argv(&["--transcribe", "a.wav", "--model", "huge"])).is_err());
        assert!(parse(&argv(&["--transcribe", "a.wav", "--device", "tpu"])).is_err());
        assert!(parse(&argv(&["--transcribe", "a.wav", "--bogus"])).is_err());
        assert!(parse(&argv(&["--transcribe", "a.wav", "--stream", "x"])).is_err());
        assert!(parse(&argv(&["--transcribe", "a.wav", "--out"])).is_err());
        assert!(parse(&argv(&["--transcribe", "a.wav", "--max-line", "200"])).is_err());
        assert!(parse(&argv(&["--transcribe", "a.wav", "--lines", "3"])).is_err());
        let a = parse(&argv(&["a.wav", "--max-line", "32", "--lines", "1"])).unwrap();
        assert_eq!(SubtitleLayout::from_config(&a.overrides), SubtitleLayout { max_line: 32, max_lines: 1 });
        assert!(parse(&argv(&["--help"])).unwrap().help);
    }

    #[test]
    fn output_paths_by_case() {
        let input = Path::new("C:/m/reuniao.mp4");
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let p = output_paths(input, None, &f(&["srt", "md"])).unwrap();
        assert_eq!(p[0].1, Path::new("C:/m/reuniao.srt"));
        assert_eq!(p[1].1, Path::new("C:/m/reuniao.md"));
        let p = output_paths(input, Some("D:/out/"), &f(&["txt", "txt_ts"])).unwrap();
        assert_eq!(p[0].1, Path::new("D:/out/reuniao.txt"));
        assert_eq!(p[1].1, Path::new("D:/out/reuniao.txt_ts.txt"));
        let p = output_paths(input, Some("D:/out/ata.docx"), &f(&["docx"])).unwrap();
        assert_eq!(p[0].1, Path::new("D:/out/ata.docx"));
        assert!(output_paths(input, Some("D:/out/ata.docx"), &f(&["docx", "srt"])).is_err());
    }

    #[test]
    fn config_overrides_and_fixes() {
        let saved = json!({"model_size": "large-v3-turbo", "device": "cuda", "refine": true, "vocabulary": "A"}).as_object().unwrap().clone();
        let ov = json!({"task": "translate", "vocabulary": "B"}).as_object().unwrap().clone();
        let c = job_config(saved, &ov, false);
        assert_eq!(c["device"], json!("cpu"));
        assert_eq!(c["model_size"], json!("medium"));
        assert_eq!(c["refine"], json!(false));
        assert_eq!(c["vocabulary"], json!("B"));
    }
}
