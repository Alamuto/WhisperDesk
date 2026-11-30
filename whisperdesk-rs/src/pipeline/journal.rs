//! Journal SQLite: estado do job, plano de chunks e resultados commitados chunk a chunk.
//!
//! Garantias:
//! - WAL + synchronous=NORMAL: queda de energia perde no máximo a última transação; o banco não corrompe.
//! - commit_chunk é uma transação idempotente (DELETE + INSERT + UPDATE): refazer um chunk nunca duplica.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::planner::ChunkPlan;
use super::pyjson;
use super::types::{SegKey, Segment, Suggestion, Word, WorkSegment};
use super::ENGINE_VERSION;

pub const SCHEMA_VERSION: i64 = 3;
pub const MAX_CHUNK_ATTEMPTS: i64 = 3;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS job (
    id                TEXT PRIMARY KEY,
    src_path          TEXT NOT NULL,
    display_name      TEXT NOT NULL,
    fingerprint       TEXT NOT NULL,
    config_json       TEXT NOT NULL,
    audio_stream      INTEGER NOT NULL,
    media_duration    REAL,
    wav_path          TEXT,
    total_samples     INTEGER,
    detected_language TEXT,
    state             TEXT NOT NULL DEFAULT 'CREATED',
    error             TEXT,
    warnings          TEXT,
    owner_pid         INTEGER,
    heartbeat         REAL,
    created_at        REAL NOT NULL,
    updated_at        REAL NOT NULL,
    finished_at       REAL
);
CREATE INDEX IF NOT EXISTS job_state ON job(state, updated_at);

CREATE TABLE IF NOT EXISTS chunk (
    job_id        TEXT NOT NULL REFERENCES job(id) ON DELETE CASCADE,
    idx           INTEGER NOT NULL,
    start_sample  INTEGER NOT NULL,
    end_sample    INTEGER NOT NULL,
    pad_left      INTEGER NOT NULL,
    pad_right     INTEGER NOT NULL,
    state         TEXT NOT NULL DEFAULT 'pending'
                  CHECK (state IN ('pending','running','done','failed')),
    attempts      INTEGER NOT NULL DEFAULT 0,
    error         TEXT,
    device        TEXT,
    compute_type  TEXT,
    batch_size    INTEGER,
    audio_s       REAL,
    elapsed_s     REAL,
    tail_text     TEXT,
    tail_logprob  REAL,
    PRIMARY KEY (job_id, idx)
);

CREATE TABLE IF NOT EXISTS segment (
    job_id            TEXT NOT NULL,
    chunk_idx         INTEGER NOT NULL,
    seq               INTEGER NOT NULL,
    start_ms          INTEGER NOT NULL,
    end_ms            INTEGER NOT NULL,
    text              TEXT NOT NULL,
    avg_logprob       REAL,
    no_speech_prob    REAL,
    compression_ratio REAL,
    speaker           TEXT,
    PRIMARY KEY (job_id, chunk_idx, seq),
    FOREIGN KEY (job_id, chunk_idx) REFERENCES chunk(job_id, idx) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS segment_time ON segment(job_id, start_ms);

CREATE TABLE IF NOT EXISTS word (
    job_id     TEXT NOT NULL,
    chunk_idx  INTEGER NOT NULL,
    seg_seq    INTEGER NOT NULL,
    seq        INTEGER NOT NULL,
    start_ms   INTEGER NOT NULL,
    end_ms     INTEGER NOT NULL,
    word       TEXT NOT NULL,
    prob       REAL NOT NULL,
    PRIMARY KEY (job_id, chunk_idx, seg_seq, seq),
    FOREIGN KEY (job_id, chunk_idx, seg_seq)
        REFERENCES segment(job_id, chunk_idx, seq) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS suggestion (
    job_id     TEXT NOT NULL,
    chunk_idx  INTEGER NOT NULL,
    seq        INTEGER NOT NULL,
    text       TEXT NOT NULL,
    words      TEXT NOT NULL,
    old_score  REAL,
    new_score  REAL,
    status     TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','accepted','rejected')),
    created_at REAL NOT NULL,
    PRIMARY KEY (job_id, chunk_idx, seq),
    FOREIGN KEY (job_id, chunk_idx, seq)
        REFERENCES segment(job_id, chunk_idx, seq) ON DELETE CASCADE
);
"#;

/// v2: edição manual de trechos (texto original preservado) e marca de diarização no job.
/// v3: revisão contextual (a tabela `suggestion` vem do SCHEMA, criado com IF NOT EXISTS).
fn migrations(v: i64) -> &'static [&'static str] {
    match v {
        2 => &[
            "ALTER TABLE segment ADD COLUMN orig_text TEXT",
            "ALTER TABLE segment ADD COLUMN orig_words TEXT",
            "ALTER TABLE job ADD COLUMN diarized INTEGER NOT NULL DEFAULT 0",
        ],
        3 => &["ALTER TABLE job ADD COLUMN refined INTEGER NOT NULL DEFAULT 0"],
        _ => &[],
    }
}

pub const RELEVANT_CONFIG_KEYS: &[&str] =
    &["model_size", "language", "task", "beam_size", "vad_filter", "audio_stream", "engine_version"];

pub const ACTIVE_STATES: &[&str] =
    &["CREATED", "EXTRACTING", "PLANNING", "TRANSCRIBING", "POSTPROCESSING", "REFINING", "DIARIZING", "PAUSED"];
pub const TERMINAL_STATES: &[&str] = &["DONE", "FAILED"];

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn file_fingerprint(path: &Path) -> Result<String> {
    let probe_bytes: u64 = 4 << 20;
    let md = std::fs::metadata(path)?;
    let size = md.len();
    let mtime_ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = Sha256::new();
    h.update(format!("{size}:{mtime_ns}").as_bytes());
    let mut f = std::fs::File::open(path)?;
    let mut buf = Vec::with_capacity(probe_bytes as usize);
    (&mut f).take(probe_bytes).read_to_end(&mut buf)?;
    h.update(&buf);
    if size > probe_bytes {
        f.seek(SeekFrom::Start(size.saturating_sub(probe_bytes)))?;
        buf.clear();
        (&mut f).take(probe_bytes).read_to_end(&mut buf)?;
        h.update(&buf);
    }
    Ok(hex::encode(h.finalize()))
}

pub fn job_id_for(fingerprint: &str, config: &Map<String, Value>) -> String {
    let mut relevant = Map::new();
    for k in RELEVANT_CONFIG_KEYS {
        relevant.insert((*k).into(), config.get(*k).cloned().unwrap_or(Value::Null));
    }
    relevant.insert("engine_version".into(), Value::String(ENGINE_VERSION.into()));
    // O vocabulário muda o texto, então outro vocabulário é outro job. Só entra quando preenchido, para que
    // os jobs sem vocabulário (todos os anteriores a ele) mantenham o mesmo id e continuem retomáveis.
    if let Some(v) = super::vocabulary::hotwords(config) {
        relevant.insert(super::vocabulary::KEY.into(), Value::String(v));
    }
    let payload = format!("{fingerprint}{}", pyjson::dumps(&Value::Object(relevant), true));
    let digest = hex::encode(Sha256::digest(payload.as_bytes()));
    digest[..24].to_string()
}

pub fn pid_alive(pid: Option<i64>) -> bool {
    let Some(pid) = pid.filter(|p| *p > 0) else { return false };
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        const STILL_ACTIVE: u32 = 259;
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32);
        if h.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        ok && code == STILL_ACTIVE
    }
    #[cfg(unix)]
    {
        let r = unsafe { libc_kill(pid as i32, 0) };
        r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(1)
    }
}

#[cfg(unix)]
extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

#[derive(Clone, Debug, Default)]
pub struct JobRow {
    pub id: String,
    pub src_path: String,
    pub display_name: String,
    pub fingerprint: String,
    pub config_json: String,
    pub audio_stream: i64,
    pub media_duration: Option<f64>,
    pub wav_path: Option<String>,
    pub total_samples: Option<i64>,
    pub detected_language: Option<String>,
    pub state: String,
    pub error: Option<String>,
    pub warnings: Option<String>,
    pub owner_pid: Option<i64>,
    pub heartbeat: Option<f64>,
    pub created_at: f64,
    pub updated_at: f64,
    pub finished_at: Option<f64>,
    pub diarized: bool,
    pub refined: bool,
}

impl JobRow {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            src_path: r.get("src_path")?,
            display_name: r.get("display_name")?,
            fingerprint: r.get("fingerprint")?,
            config_json: r.get("config_json")?,
            audio_stream: r.get("audio_stream")?,
            media_duration: r.get("media_duration")?,
            wav_path: r.get("wav_path")?,
            total_samples: r.get("total_samples")?,
            detected_language: r.get("detected_language")?,
            state: r.get("state")?,
            error: r.get("error")?,
            warnings: r.get("warnings")?,
            owner_pid: r.get("owner_pid")?,
            heartbeat: r.get("heartbeat")?,
            created_at: r.get("created_at")?,
            updated_at: r.get("updated_at")?,
            finished_at: r.get("finished_at")?,
            diarized: r.get::<_, Option<i64>>("diarized")?.unwrap_or(0) != 0,
            refined: r.get::<_, Option<i64>>("refined")?.unwrap_or(0) != 0,
        })
    }

    pub fn config(&self) -> Map<String, Value> {
        match serde_json::from_str::<Value>(&self.config_json) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ChunkRow {
    pub idx: i64,
    pub start_sample: i64,
    pub end_sample: i64,
    pub pad_left: i64,
    pub pad_right: i64,
    pub state: String,
    pub attempts: i64,
    pub error: Option<String>,
}

impl ChunkRow {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            idx: r.get("idx")?,
            start_sample: r.get("start_sample")?,
            end_sample: r.get("end_sample")?,
            pad_left: r.get("pad_left")?,
            pad_right: r.get("pad_right")?,
            state: r.get("state")?,
            attempts: r.get("attempts")?,
            error: r.get("error")?,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct ChunkMeta {
    pub device: String,
    pub compute_type: String,
    pub batch_size: i64,
    pub audio_s: f64,
    pub elapsed_s: f64,
    pub tail_text: Option<String>,
    pub tail_logprob: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub audio_s: f64,
    pub elapsed_s: f64,
    pub segments: i64,
    pub words: i64,
}

#[derive(Clone, Debug)]
pub struct SegmentKeyRow {
    pub chunk_idx: i64,
    pub seq: i64,
    pub start_ms: i64,
    pub end_ms: i64,
}

pub struct Journal {
    pub path: PathBuf,
    pub conn: Connection,
}

fn words_from_json(text: &str) -> Vec<Word> {
    serde_json::from_str::<Vec<(i64, i64, String, f64)>>(text)
        .map(|v| v.into_iter().map(|(a, b, w, p)| Word(a, b, w, p)).collect())
        .or_else(|_| {
            // tolera números como float (ex.: 1200.0)
            serde_json::from_str::<Vec<(f64, f64, String, f64)>>(text)
                .map(|v| v.into_iter().map(|(a, b, w, p)| Word(a as i64, b as i64, w, p)).collect())
        })
        .unwrap_or_default()
}

fn words_to_json(words: &[Word]) -> String {
    let v: Vec<Value> = words
        .iter()
        .map(|w| Value::Array(vec![w.0.into(), w.1.into(), Value::String(w.2.clone()), serde_json::json!(w.3)]))
        .collect();
    pyjson::dumps_unicode(&Value::Array(v))
}

impl Journal {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(p) = db_path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let conn = Connection::open(db_path)?;
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if ver < SCHEMA_VERSION {
            conn.execute_batch(SCHEMA)?;
            for v in (ver.max(1) + 1)..=SCHEMA_VERSION {
                for stmt in migrations(v) {
                    if let Err(e) = conn.execute(stmt, []) {
                        // coluna já existe (migração interrompida)
                        if !e.to_string().to_lowercase().contains("duplicate column") {
                            return Err(e.into());
                        }
                    }
                }
            }
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(Self { path: db_path.to_path_buf(), conn })
    }

    pub fn workdir(&self, job_id: &str) -> PathBuf {
        let d = self.path.parent().unwrap_or(Path::new(".")).join(job_id);
        let _ = std::fs::create_dir_all(&d);
        d
    }

    fn tx<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f(&self.conn) {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    // ---------- job ----------
    pub fn upsert_job(
        &self,
        job_id: &str,
        src_path: &str,
        fingerprint: &str,
        config: &Map<String, Value>,
        audio_stream: i64,
        media_duration: Option<f64>,
    ) -> Result<Option<JobRow>> {
        let t = now();
        let display = Path::new(src_path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let cfg = pyjson::dumps(&Value::Object(config.clone()), false);
        self.tx(|c| {
            c.execute(
                "INSERT INTO job(id, src_path, display_name, fingerprint, config_json, audio_stream,
                                 media_duration, created_at, updated_at)
                 VALUES (?,?,?,?,?,?,?,?,?)
                 ON CONFLICT(id) DO UPDATE SET src_path=excluded.src_path,
                     display_name=excluded.display_name, updated_at=excluded.updated_at",
                params![job_id, src_path, display, fingerprint, cfg, audio_stream, media_duration, t, t],
            )?;
            Ok(())
        })?;
        self.job(job_id)
    }

    pub fn job(&self, job_id: &str) -> Result<Option<JobRow>> {
        Ok(self.conn.query_row("SELECT * FROM job WHERE id=?", [job_id], JobRow::from_row).optional()?)
    }

    pub fn config(&self, job_id: &str) -> Map<String, Value> {
        self.job(job_id).ok().flatten().map(|r| r.config()).unwrap_or_default()
    }

    /// Atualiza estado + erro + campos extras. `fields` usa nomes de coluna literais (internos).
    pub fn set_state(&self, job_id: &str, state: &str, error: Option<&str>, fields: &[(&str, rusqlite::types::Value)]) -> Result<()> {
        let mut fields: Vec<(&str, rusqlite::types::Value)> = fields.to_vec();
        if TERMINAL_STATES.contains(&state) && !fields.iter().any(|(k, _)| *k == "finished_at") {
            fields.push(("finished_at", rusqlite::types::Value::Real(now())));
        }
        let cols: String = fields.iter().map(|(k, _)| format!(", {k}=?")).collect();
        let sql = format!("UPDATE job SET state=?, error=?, updated_at=?{cols} WHERE id=?");
        let mut vals: Vec<rusqlite::types::Value> = vec![
            state.to_string().into(),
            error.map(|e| rusqlite::types::Value::Text(e.to_string())).unwrap_or(rusqlite::types::Value::Null),
            now().into(),
        ];
        vals.extend(fields.into_iter().map(|(_, v)| v));
        vals.push(job_id.to_string().into());
        self.tx(|c| {
            c.execute(&sql, params_from_iter(vals))?;
            Ok(())
        })
    }

    pub fn update_fields(&self, job_id: &str, fields: &[(&str, rusqlite::types::Value)]) -> Result<()> {
        if fields.is_empty() {
            return Ok(());
        }
        let cols = fields.iter().map(|(k, _)| format!("{k}=?")).collect::<Vec<_>>().join(", ");
        let sql = format!("UPDATE job SET {cols}, updated_at=? WHERE id=?");
        let mut vals: Vec<rusqlite::types::Value> = fields.iter().map(|(_, v)| v.clone()).collect();
        vals.push(now().into());
        vals.push(job_id.to_string().into());
        self.conn.execute(&sql, params_from_iter(vals))?;
        Ok(())
    }

    pub fn add_warning(&self, job_id: &str, text: &str) -> Result<()> {
        let mut items = self.warnings(job_id);
        if !items.iter().any(|x| x == text) {
            items.push(text.to_string());
        }
        let v = Value::Array(items.into_iter().map(Value::String).collect());
        self.conn.execute("UPDATE job SET warnings=? WHERE id=?", params![pyjson::dumps_unicode(&v), job_id])?;
        Ok(())
    }

    pub fn warnings(&self, job_id: &str) -> Vec<String> {
        self.job(job_id)
            .ok()
            .flatten()
            .and_then(|r| r.warnings)
            .and_then(|w| serde_json::from_str::<Vec<String>>(&w).ok())
            .unwrap_or_default()
    }

    /// Lease: impede que dois processos vivos processem o mesmo job.
    pub fn claim(&self, job_id: &str, pid: i64, stale_after_s: f64) -> Result<bool> {
        let t = now();
        self.tx(|c| {
            let row: Option<(Option<i64>, Option<f64>)> = c
                .query_row("SELECT owner_pid, heartbeat FROM job WHERE id=?", [job_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((owner, hb)) = row else { return Ok(false) };
            if let Some(o) = owner {
                if o != pid && pid_alive(Some(o)) && (t - hb.unwrap_or(0.0)) < stale_after_s {
                    return Ok(false);
                }
            }
            c.execute("UPDATE job SET owner_pid=?, heartbeat=? WHERE id=?", params![pid, t, job_id])?;
            Ok(true)
        })
    }

    pub fn release(&self, job_id: &str, pid: i64) {
        let _ = self.conn.execute("UPDATE job SET owner_pid=NULL WHERE id=? AND owner_pid=?", params![job_id, pid]);
    }

    pub fn list_jobs(&self, states: Option<&[&str]>, limit: i64) -> Result<Vec<JobRow>> {
        let mut out = Vec::new();
        if let Some(states) = states.filter(|s| !s.is_empty()) {
            let q = vec!["?"; states.len()].join(",");
            let sql = format!("SELECT * FROM job WHERE state IN ({q}) ORDER BY updated_at DESC LIMIT ?");
            let mut vals: Vec<rusqlite::types::Value> = states.iter().map(|s| s.to_string().into()).collect();
            vals.push(limit.into());
            let mut st = self.conn.prepare(&sql)?;
            for r in st.query_map(params_from_iter(vals), JobRow::from_row)? {
                out.push(r?);
            }
        } else {
            let mut st = self.conn.prepare("SELECT * FROM job ORDER BY updated_at DESC LIMIT ?")?;
            for r in st.query_map([limit], JobRow::from_row)? {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn delete_job(&self, job_id: &str) -> Result<()> {
        self.tx(|c| {
            c.execute("DELETE FROM suggestion WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM word WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM segment WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM chunk WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM job WHERE id=?", [job_id])?;
            Ok(())
        })?;
        let _ = std::fs::remove_dir_all(self.path.parent().unwrap_or(Path::new(".")).join(job_id));
        Ok(())
    }

    /// Reinicia um job FAILED/DONE do zero (mantém o WAV se válido).
    pub fn reset_for_rerun(&self, job_id: &str) -> Result<()> {
        self.tx(|c| {
            c.execute("DELETE FROM suggestion WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM word WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM segment WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM chunk WHERE job_id=?", [job_id])?;
            c.execute(
                "UPDATE job SET state='CREATED', error=NULL, warnings=NULL, finished_at=NULL, refined=0, updated_at=? WHERE id=?",
                params![now(), job_id],
            )?;
            Ok(())
        })
    }

    // ---------- chunks ----------
    pub fn insert_plan(&self, job_id: &str, plans: &[ChunkPlan]) -> Result<()> {
        self.tx(|c| {
            c.execute("DELETE FROM suggestion WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM word WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM segment WHERE job_id=?", [job_id])?;
            c.execute("DELETE FROM chunk WHERE job_id=?", [job_id])?;
            let mut st = c.prepare(
                "INSERT INTO chunk(job_id, idx, start_sample, end_sample, pad_left, pad_right) VALUES (?,?,?,?,?,?)",
            )?;
            for p in plans {
                st.execute(params![job_id, p.idx, p.start, p.end, p.pad_left, p.pad_right])?;
            }
            Ok(())
        })
    }

    /// Acrescenta um chunk ao plano (modo ao vivo: o plano cresce a cada fala).
    pub fn add_chunk(&self, job_id: &str, idx: i64, start_sample: i64, end_sample: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO chunk(job_id, idx, start_sample, end_sample, pad_left, pad_right) VALUES (?,?,?,?,0,0)",
            params![job_id, idx, start_sample, end_sample],
        )?;
        Ok(())
    }

    /// Chunks 'running' de um processo que morreu: voltam a 'pending', ou 'failed' se excederam tentativas.
    pub fn reset_running(&self, job_id: &str) -> Result<usize> {
        self.tx(|c| {
            c.execute(
                "UPDATE chunk SET state='failed', error=COALESCE(error, 'o processo worker morreu repetidamente neste trecho') \
                 WHERE job_id=? AND state='running' AND attempts>=?",
                params![job_id, MAX_CHUNK_ATTEMPTS],
            )?;
            Ok(c.execute("UPDATE chunk SET state='pending' WHERE job_id=? AND state='running'", [job_id])?)
        })
    }

    fn chunk_query(&self, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Result<Vec<ChunkRow>> {
        let mut st = self.conn.prepare(sql)?;
        let rows = st.query_map(p, ChunkRow::from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn pending_chunks(&self, job_id: &str) -> Result<Vec<ChunkRow>> {
        self.chunk_query(
            "SELECT * FROM chunk WHERE job_id=? AND (state='pending' OR (state='failed' AND attempts<?)) ORDER BY idx",
            &[&job_id, &MAX_CHUNK_ATTEMPTS],
        )
    }

    pub fn chunks(&self, job_id: &str) -> Result<Vec<ChunkRow>> {
        self.chunk_query("SELECT * FROM chunk WHERE job_id=? ORDER BY idx", &[&job_id])
    }

    pub fn failed_chunks(&self, job_id: &str) -> Result<Vec<ChunkRow>> {
        self.chunk_query("SELECT * FROM chunk WHERE job_id=? AND state='failed' ORDER BY idx", &[&job_id])
    }

    pub fn previous_tail(&self, job_id: &str, idx: i64) -> (Option<String>, Option<f64>) {
        self.conn
            .query_row(
                "SELECT tail_text, tail_logprob FROM chunk WHERE job_id=? AND idx=? AND state='done'",
                params![job_id, idx - 1],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((None, None))
    }

    pub fn mark_running(&self, job_id: &str, idx: i64) -> Result<()> {
        self.conn.execute("UPDATE chunk SET state='running', attempts=attempts+1 WHERE job_id=? AND idx=?", params![job_id, idx])?;
        Ok(())
    }

    pub fn mark_pending(&self, job_id: &str, idx: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE chunk SET state='pending', attempts=MAX(0, attempts-1) WHERE job_id=? AND idx=?",
            params![job_id, idx],
        )?;
        Ok(())
    }

    pub fn mark_failed(&self, job_id: &str, idx: i64, error: &str) -> Result<()> {
        let e: String = error.chars().take(4000).collect();
        self.conn.execute("UPDATE chunk SET state='failed', error=? WHERE job_id=? AND idx=?", params![e, job_id, idx])?;
        Ok(())
    }

    /// Transação única e idempotente: o chunk inteiro entra ou nada entra.
    pub fn commit_chunk(&self, job_id: &str, idx: i64, segments: &[WorkSegment], meta: &ChunkMeta) -> Result<()> {
        self.tx(|c| {
            c.execute("DELETE FROM suggestion WHERE job_id=? AND chunk_idx=?", params![job_id, idx])?;
            c.execute("DELETE FROM word WHERE job_id=? AND chunk_idx=?", params![job_id, idx])?;
            c.execute("DELETE FROM segment WHERE job_id=? AND chunk_idx=?", params![job_id, idx])?;
            let mut seg_st = c.prepare(
                "INSERT INTO segment(job_id, chunk_idx, seq, start_ms, end_ms, text, avg_logprob, no_speech_prob, compression_ratio, speaker)
                 VALUES (?,?,?,?,?,?,?,?,?,?)",
            )?;
            let mut word_st = c.prepare(
                "INSERT INTO word(job_id, chunk_idx, seg_seq, seq, start_ms, end_ms, word, prob) VALUES (?,?,?,?,?,?,?,?)",
            )?;
            for (s_seq, s) in segments.iter().enumerate() {
                seg_st.execute(params![
                    job_id,
                    idx,
                    s_seq as i64,
                    s.start_ms,
                    s.end_ms,
                    s.text,
                    s.avg_logprob,
                    s.no_speech_prob,
                    s.compression_ratio,
                    s.speaker
                ])?;
                for (w_seq, w) in s.words.iter().enumerate() {
                    word_st.execute(params![job_id, idx, s_seq as i64, w_seq as i64, w.start_ms, w.end_ms, w.word, w.prob])?;
                }
            }
            c.execute(
                "UPDATE chunk SET state='done', error=NULL, device=?, compute_type=?, batch_size=?,
                     audio_s=?, elapsed_s=?, tail_text=?, tail_logprob=?
                 WHERE job_id=? AND idx=?",
                params![
                    meta.device,
                    meta.compute_type,
                    meta.batch_size,
                    meta.audio_s,
                    meta.elapsed_s,
                    meta.tail_text,
                    meta.tail_logprob,
                    job_id,
                    idx
                ],
            )?;
            c.execute("UPDATE job SET updated_at=? WHERE id=?", params![now(), job_id])?;
            Ok(())
        })
    }

    pub fn progress(&self, job_id: &str) -> (i64, i64) {
        self.conn
            .query_row(
                "SELECT SUM(state='done'), COUNT(*) FROM chunk WHERE job_id=?",
                [job_id],
                |r| Ok((r.get::<_, Option<i64>>(0)?.unwrap_or(0), r.get::<_, i64>(1)?)),
            )
            .unwrap_or((0, 0))
    }

    pub fn done_samples(&self, job_id: &str) -> i64 {
        self.conn
            .query_row(
                "SELECT COALESCE(SUM(end_sample-start_sample),0) FROM chunk WHERE job_id=? AND state IN ('done','failed')",
                [job_id],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    pub fn stats(&self, job_id: &str) -> Stats {
        let (a, e): (f64, f64) = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(audio_s),0), COALESCE(SUM(elapsed_s),0) FROM chunk WHERE job_id=? AND state='done'",
                [job_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((0.0, 0.0));
        let segs = self.conn.query_row("SELECT COUNT(*) FROM segment WHERE job_id=?", [job_id], |r| r.get(0)).unwrap_or(0);
        let words = self.conn.query_row("SELECT COUNT(*) FROM word WHERE job_id=?", [job_id], |r| r.get(0)).unwrap_or(0);
        Stats { audio_s: a, elapsed_s: e, segments: segs, words }
    }

    // ---------- leitura de resultados ----------
    /// Carrega segmentos com palavras (tuplas compactas). Duas varreduras sequenciais, O(n).
    pub fn segments_with_words(&self, job_id: &str) -> Result<Vec<Segment>> {
        let mut words: HashMap<(i64, i64), Vec<Word>> = HashMap::new();
        {
            let mut st = self.conn.prepare(
                "SELECT chunk_idx, seg_seq, start_ms, end_ms, word, prob FROM word WHERE job_id=? ORDER BY chunk_idx, seg_seq, seq",
            )?;
            let mut rows = st.query([job_id])?;
            while let Some(r) = rows.next()? {
                words.entry((r.get(0)?, r.get(1)?)).or_default().push(Word(r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?));
            }
        }
        let mut out = Vec::new();
        {
            let mut st = self.conn.prepare(
                "SELECT chunk_idx, seq, start_ms, end_ms, text, avg_logprob, speaker, orig_text, no_speech_prob FROM segment \
                 WHERE job_id=? ORDER BY chunk_idx, seq",
            )?;
            let mut rows = st.query([job_id])?;
            while let Some(r) = rows.next()? {
                let key: SegKey = (r.get(0)?, r.get(1)?);
                out.push(Segment {
                    start_ms: r.get(2)?,
                    end_ms: r.get(3)?,
                    text: r.get(4)?,
                    avg_logprob: r.get(5)?,
                    speaker: r.get(6)?,
                    edited: r.get::<_, Option<String>>(7)?.is_some(),
                    no_speech_prob: r.get(8)?,
                    words: words.remove(&key).unwrap_or_default(),
                    key,
                    ..Default::default()
                });
            }
        }
        let sugg = self.suggestions(job_id)?;
        if !sugg.is_empty() {
            for s in out.iter_mut() {
                if let Some(h) = sugg.get(&s.key) {
                    s.suggestion = Some(h.clone());
                }
            }
        }
        out.sort_by_key(|s| s.start_ms);
        Ok(out)
    }

    // ---------- revisão contextual ----------
    /// Sugestões pendentes por trecho.
    pub fn suggestions(&self, job_id: &str) -> Result<HashMap<SegKey, Suggestion>> {
        let mut st = self.conn.prepare("SELECT chunk_idx, seq, text, words FROM suggestion WHERE job_id=? AND status='pending'")?;
        let mut rows = st.query([job_id])?;
        let mut out = HashMap::new();
        while let Some(r) = rows.next()? {
            let words: String = r.get(3)?;
            out.insert((r.get(0)?, r.get(1)?), Suggestion { text: r.get(2)?, words: words_from_json(&words) });
        }
        Ok(out)
    }

    pub fn resolved_suggestion_keys(&self, job_id: &str) -> Result<HashSet<SegKey>> {
        let mut st = self.conn.prepare("SELECT chunk_idx, seq FROM suggestion WHERE job_id=? AND status!='pending'")?;
        let rows = st.query_map([job_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
    }

    pub fn clear_pending_suggestions(&self, job_id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM suggestion WHERE job_id=? AND status='pending'", [job_id])?;
        Ok(())
    }

    /// items: [(key, texto, palavras, score_antigo, score_novo)].
    pub fn add_suggestions(&self, job_id: &str, items: &[(SegKey, String, Vec<Word>, f64, f64)]) -> Result<()> {
        let t = now();
        self.tx(|c| {
            let mut st = c.prepare(
                "INSERT OR REPLACE INTO suggestion(job_id, chunk_idx, seq, text, words, old_score, new_score, status, created_at) \
                 VALUES (?,?,?,?,?,?,?,'pending',?)",
            )?;
            for (k, text, words, old, new) in items {
                st.execute(params![job_id, k.0, k.1, text, words_to_json(words), old, new, t])?;
            }
            Ok(())
        })
    }

    /// Aceita (aplica como edição, com o original restaurável) ou recusa uma sugestão pendente.
    pub fn resolve_suggestion(&self, job_id: &str, key: SegKey, accept: bool) -> Result<bool> {
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT text, words FROM suggestion WHERE job_id=? AND chunk_idx=? AND seq=? AND status='pending'",
                params![job_id, key.0, key.1],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((text, words)) = row else { return Ok(false) };
        if accept {
            self.edit_segment(job_id, key, &text, &words_from_json(&words), true)?;
        }
        self.conn.execute(
            "UPDATE suggestion SET status=? WHERE job_id=? AND chunk_idx=? AND seq=?",
            params![if accept { "accepted" } else { "rejected" }, job_id, key.0, key.1],
        )?;
        Ok(true)
    }

    // ---------- edição e falantes ----------
    pub fn segment_keys(&self, job_id: &str) -> Result<Vec<SegmentKeyRow>> {
        let mut st = self.conn.prepare(
            "SELECT chunk_idx, seq, start_ms, end_ms FROM segment WHERE job_id=? ORDER BY start_ms, chunk_idx, seq",
        )?;
        let rows = st.query_map([job_id], |r| {
            Ok(SegmentKeyRow { chunk_idx: r.get(0)?, seq: r.get(1)?, start_ms: r.get(2)?, end_ms: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// assignments: [(chunk_idx, seq, rótulo)]. Marca o job como diarizado.
    pub fn set_speakers(&self, job_id: &str, assignments: &[(i64, i64, Option<String>)]) -> Result<()> {
        self.tx(|c| {
            c.execute("UPDATE segment SET speaker=NULL WHERE job_id=?", [job_id])?;
            let mut st = c.prepare("UPDATE segment SET speaker=? WHERE job_id=? AND chunk_idx=? AND seq=?")?;
            for (ci, sq, sp) in assignments {
                st.execute(params![sp, job_id, ci, sq])?;
            }
            c.execute(
                "UPDATE job SET diarized=?, updated_at=? WHERE id=?",
                params![if assignments.is_empty() { 0 } else { 1 }, now(), job_id],
            )?;
            Ok(())
        })
    }

    /// Falantes na ordem da primeira fala.
    pub fn speakers(&self, job_id: &str) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT speaker, MIN(start_ms) t FROM segment WHERE job_id=? AND speaker IS NOT NULL GROUP BY speaker ORDER BY t",
        )?;
        let rows = st.query_map([job_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    }

    pub fn rename_speaker(&self, job_id: &str, old: &str, new: &str) -> Result<usize> {
        let new = new.trim();
        if new.is_empty() || new == old {
            return Ok(0);
        }
        self.tx(|c| {
            let n = c.execute("UPDATE segment SET speaker=? WHERE job_id=? AND speaker=?", params![new, job_id, old])?;
            c.execute("UPDATE job SET updated_at=? WHERE id=?", params![now(), job_id])?;
            Ok(n)
        })
    }

    pub fn set_segment_speaker(&self, job_id: &str, key: SegKey, speaker: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE segment SET speaker=? WHERE job_id=? AND chunk_idx=? AND seq=?",
            params![speaker, job_id, key.0, key.1],
        )?;
        Ok(())
    }

    /// Substitui o texto (e as palavras realinhadas) de um trecho, preservando o original na 1ª edição.
    pub fn edit_segment(&self, job_id: &str, key: SegKey, text: &str, words: &[Word], keep_suggestion: bool) -> Result<()> {
        let (ci, sq) = key;
        self.tx(|c| {
            if !keep_suggestion {
                // editado à mão: a sugestão pendente perdeu o sentido
                c.execute(
                    "UPDATE suggestion SET status='rejected' WHERE job_id=? AND chunk_idx=? AND seq=? AND status='pending'",
                    params![job_id, ci, sq],
                )?;
            }
            let row: Option<(String, Option<String>)> = c
                .query_row(
                    "SELECT text, orig_text FROM segment WHERE job_id=? AND chunk_idx=? AND seq=?",
                    params![job_id, ci, sq],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((cur_text, orig)) = row else { return Err(anyhow!("trecho inexistente: {key:?}")) };
            if orig.is_none() {
                let old = load_words(c, job_id, ci, sq)?;
                c.execute(
                    "UPDATE segment SET orig_text=?, orig_words=? WHERE job_id=? AND chunk_idx=? AND seq=?",
                    params![cur_text, words_to_json(&old), job_id, ci, sq],
                )?;
            }
            replace_words(c, job_id, ci, sq, text, words)
        })
    }

    pub fn restore_segment(&self, job_id: &str, key: SegKey) -> Result<bool> {
        let (ci, sq) = key;
        self.tx(|c| {
            let row: Option<(Option<String>, Option<String>)> = c
                .query_row(
                    "SELECT orig_text, orig_words FROM segment WHERE job_id=? AND chunk_idx=? AND seq=?",
                    params![job_id, ci, sq],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((Some(orig_text), orig_words)) = row else { return Ok(false) };
            let words = words_from_json(orig_words.as_deref().unwrap_or("[]"));
            replace_words(c, job_id, ci, sq, &orig_text, &words)?;
            c.execute(
                "UPDATE segment SET orig_text=NULL, orig_words=NULL WHERE job_id=? AND chunk_idx=? AND seq=?",
                params![job_id, ci, sq],
            )?;
            Ok(true)
        })
    }

    pub fn segment_words(&self, job_id: &str, key: SegKey) -> Result<Vec<Word>> {
        load_words(&self.conn, job_id, key.0, key.1)
    }

    // ---------- desfazer/refazer ----------
    /// Estado editável dos trechos `keys` (os que não existem ficam de fora).
    pub fn snapshot_segments(&self, job_id: &str, keys: &[SegKey]) -> Result<Vec<SegSnapshot>> {
        let mut out = Vec::with_capacity(keys.len());
        let mut st = self.conn.prepare(
            "SELECT s.text, s.orig_text, s.orig_words, s.speaker, g.status FROM segment s \
             LEFT JOIN suggestion g ON g.job_id = s.job_id AND g.chunk_idx = s.chunk_idx AND g.seq = s.seq \
             WHERE s.job_id=? AND s.chunk_idx=? AND s.seq=?",
        )?;
        for &key in keys {
            let row = st
                .query_row(params![job_id, key.0, key.1], |r| {
                    Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .optional()?;
            if let Some((text, orig_text, orig_words, speaker, suggestion)) = row {
                let words = load_words(&self.conn, job_id, key.0, key.1)?;
                out.push(SegSnapshot { key, text, words, orig_text, orig_words, speaker, suggestion });
            }
        }
        Ok(out)
    }

    /// Volta os trechos ao estado de um `snapshot_segments`, numa transação só.
    pub fn restore_snapshots(&self, job_id: &str, snaps: &[SegSnapshot]) -> Result<()> {
        self.tx(|c| {
            for s in snaps {
                let (ci, sq) = s.key;
                replace_words(c, job_id, ci, sq, &s.text, &s.words)?;
                c.execute(
                    "UPDATE segment SET orig_text=?, orig_words=?, speaker=? WHERE job_id=? AND chunk_idx=? AND seq=?",
                    params![s.orig_text, s.orig_words, s.speaker, job_id, ci, sq],
                )?;
                if let Some(status) = &s.suggestion {
                    c.execute(
                        "UPDATE suggestion SET status=? WHERE job_id=? AND chunk_idx=? AND seq=?",
                        params![status, job_id, ci, sq],
                    )?;
                }
            }
            Ok(())
        })
    }

    pub fn speaker_keys(&self, job_id: &str, speaker: &str) -> Result<Vec<SegKey>> {
        let mut st = self.conn.prepare("SELECT chunk_idx, seq FROM segment WHERE job_id=? AND speaker=?")?;
        let rows = st.query_map(params![job_id, speaker], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

/// O que uma edição pode mudar num trecho: texto, palavras, original preservado, falante e a sugestão.
#[derive(Clone, Debug, PartialEq)]
pub struct SegSnapshot {
    pub key: SegKey,
    pub text: String,
    pub words: Vec<Word>,
    pub orig_text: Option<String>,
    pub orig_words: Option<String>,
    pub speaker: Option<String>,
    /// status da sugestão do trecho, se houver uma
    pub suggestion: Option<String>,
}

fn load_words(c: &Connection, job_id: &str, ci: i64, sq: i64) -> Result<Vec<Word>> {
    let mut st = c.prepare("SELECT start_ms, end_ms, word, prob FROM word WHERE job_id=? AND chunk_idx=? AND seg_seq=? ORDER BY seq")?;
    let rows = st.query_map(params![job_id, ci, sq], |r| Ok(Word(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn replace_words(c: &Connection, job_id: &str, ci: i64, sq: i64, text: &str, words: &[Word]) -> Result<()> {
    c.execute("UPDATE segment SET text=? WHERE job_id=? AND chunk_idx=? AND seq=?", params![text, job_id, ci, sq])?;
    c.execute("DELETE FROM word WHERE job_id=? AND chunk_idx=? AND seg_seq=?", params![job_id, ci, sq])?;
    let mut st = c.prepare("INSERT INTO word(job_id, chunk_idx, seg_seq, seq, start_ms, end_ms, word, prob) VALUES (?,?,?,?,?,?,?,?)")?;
    for (i, w) in words.iter().enumerate() {
        st.execute(params![job_id, ci, sq, i as i64, w.0, w.1, w.2, w.3])?;
    }
    c.execute("UPDATE job SET updated_at=? WHERE id=?", params![now(), job_id])?;
    Ok(())
}

/// Gera palavras com tempo para um texto editado.
///
/// Mesmo número de palavras: mantém os tempos originais (correção de grafia, o caso comum).
/// Caso contrário: distribui o intervalo do trecho proporcionalmente ao tamanho de cada palavra,
/// respeitando o início e o fim reais da fala quando há palavras originais.
pub fn realign_words(old_words: &[Word], new_text: &str, start_ms: i64, end_ms: i64) -> Vec<Word> {
    let toks: Vec<&str> = new_text.split_whitespace().collect();
    if toks.is_empty() {
        return Vec::new();
    }
    if !old_words.is_empty() && old_words.len() == toks.len() {
        return old_words
            .iter()
            .zip(toks.iter())
            .map(|(w, t)| Word(w.0, w.1, format!(" {t}"), if w.2.trim() == *t { w.3 } else { 1.0 }))
            .collect();
    }
    let a = old_words.first().map(|w| w.0).unwrap_or(start_ms);
    let b = old_words.last().map(|w| w.1).unwrap_or(end_ms);
    let b = b.max(a + 10 * toks.len() as i64);
    let weights: Vec<i64> = toks.iter().map(|t| t.chars().count() as i64 + 1).collect();
    let total: i64 = weights.iter().sum();
    let mut out = Vec::new();
    let mut acc = 0;
    for (t, w) in toks.iter().zip(weights.iter()) {
        let s = a + (b - a) * acc / total;
        acc += w;
        let e = a + (b - a) * acc / total;
        out.push(Word(s, e, format!(" {t}"), 1.0));
    }
    out
}

/// Thread que renova o lease do job a cada `interval` s, com conexão SQLite própria.
pub struct Heartbeat {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Heartbeat {
    pub fn start(db_path: &Path, job_id: &str, pid: i64, interval: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let db = db_path.to_path_buf();
        let jid = job_id.to_string();
        let handle = std::thread::Builder::new()
            .name("journal-heartbeat".into())
            .spawn(move || {
                let Ok(conn) = Connection::open(&db) else { return };
                let _ = conn.busy_timeout(Duration::from_secs(30));
                let step = Duration::from_millis(100);
                let mut waited = Duration::ZERO;
                while !s2.load(Ordering::Relaxed) {
                    std::thread::sleep(step);
                    waited += step;
                    if waited >= interval {
                        waited = Duration::ZERO;
                        let _ = conn.execute("UPDATE job SET heartbeat=? WHERE id=? AND owner_pid=?", params![now(), jid, pid]);
                    }
                }
            })
            .ok();
        Self { stop, handle }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocabulary_changes_job_id_only_when_filled() {
        let cfg = |v: Option<Value>| {
            let mut m = serde_json::json!({"model_size": "small", "language": "pt"}).as_object().unwrap().clone();
            if let Some(v) = v {
                m.insert("vocabulary".into(), v);
            }
            m
        };
        let base = job_id_for("fp", &cfg(None));
        // id fixo de antes do vocabulário: os jobs antigos continuam retomáveis
        assert_eq!(base, job_id_for("fp", &cfg(Some(Value::Null))));
        assert_eq!(base, job_id_for("fp", &cfg(Some(Value::String("  , ".into())))));
        let a = job_id_for("fp", &cfg(Some(Value::String("Kubernetes, gRPC".into()))));
        assert_ne!(base, a);
        assert_eq!(a, job_id_for("fp", &cfg(Some(Value::String(" Kubernetes ;gRPC\n".into())))));
    }

    #[test]
    fn realign_same_count_keeps_times() {
        let old = vec![Word(0, 100, " ola".into(), 0.4), Word(100, 200, " mundo".into(), 0.9)];
        let out = realign_words(&old, "olá mundo", 0, 200);
        assert_eq!(out[0].0, 0);
        assert_eq!(out[0].3, 1.0);
        assert_eq!(out[1].3, 0.9);
    }

    #[test]
    fn journal_roundtrip() {
        let dir = std::env::temp_dir().join(format!("wd-test-{}", uuid::Uuid::new_v4().simple()));
        let j = Journal::open(&dir.join("journal.db")).unwrap();
        let cfg = Map::new();
        j.upsert_job("j1", "C:/x/a.wav", "fp", &cfg, 0, Some(1.0)).unwrap();
        j.insert_plan("j1", &[ChunkPlan { idx: 0, start: 0, end: 16000, pad_left: 0, pad_right: 0, forced: false }]).unwrap();
        let seg = WorkSegment {
            start_ms: 0,
            end_ms: 900,
            text: "oi".into(),
            words: vec![super::super::types::RawWord { start_ms: 0, end_ms: 900, word: " oi".into(), prob: 0.3 }],
            ..Default::default()
        };
        j.commit_chunk("j1", 0, &[seg], &ChunkMeta::default()).unwrap();
        let segs = j.segments_with_words("j1").unwrap();
        assert_eq!(segs.len(), 1);
        j.edit_segment("j1", (0, 0), "olá", &realign_words(&segs[0].words, "olá", 0, 900), false).unwrap();
        assert!(j.segments_with_words("j1").unwrap()[0].edited);
        assert!(j.restore_segment("j1", (0, 0)).unwrap());
        assert_eq!(j.segments_with_words("j1").unwrap()[0].text, "oi");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn snapshots_undo_and_redo_edits() {
        let dir = std::env::temp_dir().join(format!("wd-test-{}", uuid::Uuid::new_v4().simple()));
        let j = Journal::open(&dir.join("journal.db")).unwrap();
        j.upsert_job("j1", "C:/x/a.wav", "fp", &Map::new(), 0, Some(1.0)).unwrap();
        j.insert_plan("j1", &[ChunkPlan { idx: 0, start: 0, end: 16000, pad_left: 0, pad_right: 0, forced: false }]).unwrap();
        let w = |t: &str, a, b| super::super::types::RawWord { start_ms: a, end_ms: b, word: format!(" {t}"), prob: 0.4 };
        let segs = [
            WorkSegment { start_ms: 0, end_ms: 900, text: "oi gente".into(), words: vec![w("oi", 0, 400), w("gente", 400, 900)], ..Default::default() },
            WorkSegment { start_ms: 1000, end_ms: 1900, text: "tudo bem".into(), words: vec![w("tudo", 1000, 1400), w("bem", 1400, 1900)], ..Default::default() },
        ];
        j.commit_chunk("j1", 0, &segs, &ChunkMeta::default()).unwrap();
        j.conn
            .execute(
                "INSERT INTO suggestion (job_id, chunk_idx, seq, text, words, created_at) VALUES ('j1', 0, 1, 'tudo bom', '[]', 0)",
                [],
            )
            .unwrap();
        let keys = [(0, 0), (0, 1), (9, 9)];
        let before = j.snapshot_segments("j1", &keys).unwrap();
        assert_eq!(before.len(), 2, "trecho inexistente fica de fora");
        assert_eq!(before[1].suggestion.as_deref(), Some("pending"));

        // edição à mão (rejeita a sugestão), aceitar sugestão e trocar falante
        let words0 = j.segment_words("j1", (0, 0)).unwrap();
        j.edit_segment("j1", (0, 0), "olá gente", &realign_words(&words0, "olá gente", 0, 900), false).unwrap();
        assert!(j.resolve_suggestion("j1", (0, 1), true).unwrap());
        j.set_segment_speaker("j1", (0, 0), Some("Ana")).unwrap();
        let after = j.snapshot_segments("j1", &keys).unwrap();
        assert_ne!(after, before);
        assert_eq!(j.speaker_keys("j1", "Ana").unwrap(), [(0, 0)]);

        j.restore_snapshots("j1", &before).unwrap();
        assert_eq!(j.snapshot_segments("j1", &keys).unwrap(), before, "desfazer volta tudo");
        assert_eq!(j.suggestions("j1").unwrap().len(), 1, "a sugestão volta a ficar pendente");
        assert!(!j.segments_with_words("j1").unwrap()[0].edited);

        j.restore_snapshots("j1", &after).unwrap();
        assert_eq!(j.snapshot_segments("j1", &keys).unwrap(), after, "refazer reaplica");
        assert_eq!(j.segments_with_words("j1").unwrap()[1].text, "tudo bom");
        drop(j);
        let _ = std::fs::remove_dir_all(dir);
    }
}
