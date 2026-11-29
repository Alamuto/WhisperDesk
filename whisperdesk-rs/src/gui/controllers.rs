//! Executa jobs de transcrição num processo separado e repassa os eventos à GUI (JobController),
//! e baixa o pacote GPU numa thread (GpuPackTask).
//!
//! Isola a UI de falhas nativas: se o processo morrer sem relatar um estado terminal, o job é
//! reiniciado a partir do checkpoint no journal (até MAX_RESTARTS vezes; a partir da segunda
//! falha, força CPU).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crossbeam_channel::{Receiver, TryRecvError};
use serde_json::{json, Value};

use crate::pipeline::service;

const MAX_RESTARTS: u32 = 3;
const CANCEL_GRACE_S: f64 = 10.0;

pub enum JobOut {
    Event(String, Value),
    /// (job_id, outcome: done|paused|failed, payload)
    Finished(String, String, Value),
}

/// Processo filho com saída JSON por linha.
pub struct WorkerProc {
    pub child: Child,
    pub stdin: Option<ChildStdin>,
    pub rx: Receiver<(String, Value)>,
}

pub fn spawn_worker(flag: &str, job_id: &str) -> anyhow::Result<WorkerProc> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg(flag).arg(job_id).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("stdout"))?;
    let stdin = child.stdin.take();
    let (tx, rx) = crossbeam_channel::unbounded();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                let kind = v.get("kind").and_then(|k| k.as_str()).unwrap_or("").to_string();
                let payload = v.get("payload").cloned().unwrap_or(Value::Null);
                if !kind.is_empty() && tx.send((kind, payload)).is_err() {
                    break;
                }
            }
        }
    });
    Ok(WorkerProc { child, stdin, rx })
}

#[derive(Default)]
pub struct JobController {
    proc: Option<WorkerProc>,
    job_id: Option<String>,
    restarts: u32,
    terminal: Option<(String, Value)>,
    cancel_at: Option<Instant>,
}

impl JobController {
    pub fn job_id(&self) -> Option<&str> {
        self.job_id.as_deref()
    }

    pub fn is_running(&self) -> bool {
        self.proc.is_some()
    }

    pub fn start(&mut self, job_id: &str) -> anyhow::Result<()> {
        if self.proc.is_some() {
            anyhow::bail!("Já existe um job em execução.");
        }
        self.job_id = Some(job_id.to_string());
        self.restarts = 0;
        self.spawn()
    }

    fn spawn(&mut self) -> anyhow::Result<()> {
        self.terminal = None;
        self.cancel_at = None;
        let jid = self.job_id.clone().unwrap_or_default();
        self.proc = Some(spawn_worker("--worker", &jid)?);
        Ok(())
    }

    /// Pausa cooperativa (o progresso fica salvo); força o término após CANCEL_GRACE_S.
    pub fn cancel(&mut self) {
        let Some(p) = self.proc.as_mut() else { return };
        if self.cancel_at.is_none() {
            if let Some(s) = p.stdin.as_mut() {
                let _ = s.write_all(b"cancel\n");
                let _ = s.flush();
            }
            self.cancel_at = Some(Instant::now());
        }
    }

    /// Fechamento da janela: pausa e aguarda (bloqueante, com limite).
    pub fn shutdown(&mut self) {
        if self.proc.is_none() {
            return;
        }
        self.cancel();
        let t0 = Instant::now();
        loop {
            let done = self.proc.as_mut().map(|p| matches!(p.child.try_wait(), Ok(Some(_)))).unwrap_or(true);
            if done {
                break;
            }
            if t0.elapsed().as_secs_f64() > CANCEL_GRACE_S {
                if let Some(p) = self.proc.as_mut() {
                    let _ = p.child.kill();
                    let _ = p.child.wait();
                }
                self.mark_paused(None);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        self.proc = None;
    }

    fn drain(&mut self, out: &mut Vec<JobOut>) {
        let Some(p) = self.proc.as_ref() else { return };
        for _ in 0..500 {
            match p.rx.try_recv() {
                Ok((kind, payload)) => {
                    if matches!(kind.as_str(), "done" | "paused" | "error") {
                        self.terminal = Some((kind.clone(), payload.clone()));
                    }
                    out.push(JobOut::Event(kind, payload));
                }
                Err(_) => break,
            }
        }
    }

    pub fn pump(&mut self) -> Vec<JobOut> {
        let mut out = Vec::new();
        if self.proc.is_none() {
            return out;
        }
        self.drain(&mut out);
        let alive = {
            let p = self.proc.as_mut().unwrap();
            !matches!(p.child.try_wait(), Ok(Some(_)))
        };
        if let Some(at) = self.cancel_at {
            if alive && at.elapsed().as_secs_f64() > CANCEL_GRACE_S {
                log::warn!("Worker não respondeu ao cancelamento; encerrando o processo.");
                if let Some(p) = self.proc.as_mut() {
                    let _ = p.child.kill();
                    let _ = p.child.wait();
                }
                self.mark_paused(None);
                self.terminal = Some(("paused".into(), Value::Null));
            } else if alive {
                return out;
            }
        } else if alive {
            return out;
        }
        // processo terminou: drena o que ainda estiver no pipe
        if let Some(p) = self.proc.as_ref() {
            let t0 = Instant::now();
            loop {
                match p.rx.try_recv() {
                    Ok((kind, payload)) => {
                        if matches!(kind.as_str(), "done" | "paused" | "error") {
                            self.terminal = Some((kind.clone(), payload.clone()));
                        }
                        out.push(JobOut::Event(kind, payload));
                    }
                    Err(TryRecvError::Disconnected) => break,
                    Err(TryRecvError::Empty) => {
                        if t0.elapsed().as_millis() > 300 {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
            }
        }
        let code = self.proc.as_mut().and_then(|p| p.child.try_wait().ok().flatten()).and_then(|s| s.code());
        let jid = self.job_id.clone().unwrap_or_default();
        let term = self.terminal.take();
        let cancelled = self.cancel_at.is_some();
        self.proc = None;
        self.cancel_at = None;
        if let Some((kind, payload)) = term {
            let outcome = match kind.as_str() {
                "done" => "done",
                "paused" => "paused",
                _ => "failed",
            };
            out.push(JobOut::Finished(jid, outcome.into(), payload));
            return out;
        }
        if cancelled {
            self.mark_paused(Some(&jid));
            out.push(JobOut::Finished(jid, "paused".into(), Value::Null));
            return out;
        }
        self.restarts += 1;
        let code_s = code.map(|c| c.to_string()).unwrap_or_else(|| "None".into());
        if self.restarts > MAX_RESTARTS {
            let msg = format!(
                "O processo de transcrição terminou inesperadamente {} vezes (código {code_s}). O progresso foi salvo; tente novamente ou use CPU.",
                MAX_RESTARTS + 1
            );
            let _ = service::journal().set_state(&jid, "FAILED", Some(&format!("WORKER_CRASH exit={code_s}")), &[]);
            out.push(JobOut::Finished(jid, "failed".into(), json!({"code": "WORKER_CRASH", "message": msg})));
            return out;
        }
        let mut note =
            format!("O processo de transcrição terminou inesperadamente (código {code_s}); retomando do último checkpoint…");
        if self.restarts >= 2 {
            self.force_cpu(&jid);
            note.push_str(" (modo CPU)");
        }
        out.push(JobOut::Event("warning".into(), Value::String(note)));
        self.job_id = Some(jid);
        if let Err(e) = self.spawn() {
            out.push(JobOut::Finished(
                self.job_id.clone().unwrap_or_default(),
                "failed".into(),
                json!({"code": "SPAWN", "message": e.to_string()}),
            ));
        }
        out
    }

    fn force_cpu(&self, jid: &str) {
        let j = service::journal();
        if let Ok(Some(row)) = j.job(jid) {
            let mut cfg = row.config();
            cfg.insert("device".into(), json!("cpu"));
            let s = Value::Object(cfg).to_string();
            let _ = j.update_fields(jid, &[("config_json", rusqlite::types::Value::Text(s))]);
        }
    }

    fn mark_paused(&self, jid: Option<&str>) {
        let Some(jid) = jid.map(|s| s.to_string()).or_else(|| self.job_id.clone()) else { return };
        let j = service::journal();
        if let Ok(Some(row)) = j.job(&jid) {
            if row.state != "DONE" && row.state != "FAILED" {
                let _ = j.set_state(&jid, "PAUSED", None, &[]);
            }
        }
    }
}

// ====================================================================== pacote GPU
pub enum GpuMsg {
    Progress(u64, u64),
    Ready,
    Failed(String),
}

#[derive(Default)]
pub struct GpuPackTask {
    rx: Option<Receiver<GpuMsg>>,
    cancel: Option<Arc<AtomicBool>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl GpuPackTask {
    pub fn is_running(&self) -> bool {
        self.rx.is_some()
    }

    pub fn start(&mut self) {
        if self.is_running() {
            return;
        }
        let (tx, rx) = crossbeam_channel::unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        self.handle = Some(std::thread::spawn(move || {
            let mut last = u64::MAX;
            let res = crate::gpu_pack::install(
                |done, total| {
                    let mb = done >> 20;
                    if mb != last {
                        last = mb;
                        let _ = tx.send(GpuMsg::Progress(mb, (total >> 20).max(1)));
                    }
                },
                Some(&c),
            );
            match res {
                Ok(_) => {
                    crate::runtime::activate_cuda_dirs();
                    crate::app_core::gpu_monitor::refresh_cuda();
                    let _ = tx.send(GpuMsg::Ready);
                }
                Err(e) => {
                    let msg = if c.load(Ordering::Relaxed) { String::new() } else { e.to_string() };
                    log::error!("Pacote GPU: {msg}");
                    let _ = tx.send(GpuMsg::Failed(msg));
                }
            }
        }));
        self.rx = Some(rx);
        self.cancel = Some(cancel);
    }

    pub fn pump(&mut self) -> Vec<GpuMsg> {
        let mut out = Vec::new();
        let mut finished = false;
        if let Some(rx) = self.rx.as_ref() {
            while let Ok(m) = rx.try_recv() {
                if matches!(m, GpuMsg::Ready | GpuMsg::Failed(_)) {
                    finished = true;
                }
                out.push(m);
            }
        }
        if finished {
            self.rx = None;
            self.cancel = None;
            self.handle = None;
        }
        out
    }

    pub fn shutdown(&mut self) {
        if let Some(c) = self.cancel.as_ref() {
            c.store(true, Ordering::Relaxed);
        }
        if let Some(h) = self.handle.take() {
            let t0 = Instant::now();
            while !h.is_finished() && t0.elapsed().as_secs() < 5 {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}
