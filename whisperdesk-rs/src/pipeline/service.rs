//! Fachada usada pela UI: criação/retomada de jobs, histórico, carga de resultados e exportação.

use std::path::Path;

use anyhow::{anyhow, Result};
use once_cell::sync::Lazy;
use parking_lot::{Mutex, MutexGuard};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};

use super::exporters::{export_segments, SubtitleLayout};
use super::journal::{file_fingerprint, job_id_for, realign_words, JobRow, Journal, ACTIVE_STATES};
use super::pyjson;
use super::types::{SegKey, Segment, Word};
use super::ENGINE_VERSION;
use crate::{config as app_config, paths};

static JOURNAL: Lazy<Mutex<Option<Journal>>> = Lazy::new(|| Mutex::new(None));

pub struct JournalGuard(MutexGuard<'static, Option<Journal>>);

impl std::ops::Deref for JournalGuard {
    type Target = Journal;
    fn deref(&self) -> &Journal {
        self.0.as_ref().unwrap()
    }
}

/// Conexão do processo da UI.
pub fn journal() -> JournalGuard {
    let mut g = JOURNAL.lock();
    if g.is_none() {
        *g = Some(Journal::open(&paths::journal_path()).expect("journal"));
    }
    JournalGuard(g)
}

pub fn close() {
    *JOURNAL.lock() = None;
}

pub const JOB_CONFIG_KEYS: &[&str] = &[
    "model_size",
    "language",
    "task",
    "device",
    "compute_type",
    "vad_filter",
    "beam_size",
    "temperature",
    "audio_stream",
    "diarize",
    "num_speakers",
    "speaker_label",
    "refine",
    super::vocabulary::KEY,
];

fn job_cfg(cfg: &Map<String, Value>) -> Map<String, Value> {
    let mut m = Map::new();
    for k in JOB_CONFIG_KEYS {
        m.insert((*k).into(), cfg.get(*k).cloned().unwrap_or(Value::Null));
    }
    m
}

/// Ajustes de um job antes de criá-lo. Sem CUDA, roda na CPU. Numa tradução, usa um modelo que traduz (o
/// escolhido continua salvo na configuração; só este trabalho troca) e desliga o refinamento.
pub fn fix_job_config(cfg: &mut Map<String, Value>, cuda_available: bool) {
    if cfg.get("device").and_then(|v| v.as_str()) == Some("cuda") && !cuda_available {
        cfg.insert("device".into(), json!("cpu"));
    }
    if cfg.get("task").and_then(|v| v.as_str()) == Some("translate") {
        let model = cfg.get("model_size").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let gpu = cfg.get("device").and_then(|v| v.as_str()) == Some("cuda");
        let tm = super::models::translation_model(&model, gpu).to_string();
        if tm != model {
            log::info!(target: "whisperdesk", "Tradução: {model} não traduz; usando {tm}");
            cfg.insert("model_size".into(), json!(tm));
        }
        cfg.insert("refine".into(), json!(false));
    }
}

fn basename(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.to_string())
}

/// Retorna (job_id, estado). Mesmo arquivo + mesma config relevante = mesmo job (retomável).
pub fn create_or_resume_job(src_path: &str, cfg: &Map<String, Value>, audio_stream: i64, media_duration: Option<f64>) -> Result<(String, String)> {
    let j = journal();
    let mut jc = job_cfg(cfg);
    jc.insert("audio_stream".into(), audio_stream.into());
    jc.insert("engine_version".into(), ENGINE_VERSION.into());
    let fp = file_fingerprint(Path::new(src_path))?;
    let jid = job_id_for(&fp, &jc);
    if let Some(existing) = j.job(&jid)? {
        let mut merged = existing.config();
        for (k, v) in jc {
            merged.insert(k, v);
        }
        j.update_fields(
            &jid,
            &[
                ("config_json", pyjson::dumps(&Value::Object(merged), false).into()),
                ("src_path", src_path.to_string().into()),
                ("display_name", basename(src_path).into()),
            ],
        )?;
        if existing.state == "FAILED" {
            let st = if j.chunks(&jid)?.is_empty() { "CREATED" } else { "PAUSED" };
            j.set_state(&jid, st, None, &[])?;
        }
        let state = j.job(&jid)?.map(|r| r.state).unwrap_or_default();
        return Ok((jid, state));
    }
    j.upsert_job(&jid, src_path, &fp, &jc, audio_stream, media_duration)?;
    Ok((jid, "CREATED".into()))
}

/// Job de uma sessão ao vivo: a origem é a gravação WAV feita pela própria GUI.
pub fn create_live_job(wav_path: &str, cfg: &Map<String, Value>) -> Result<String> {
    let j = journal();
    let mut jc = job_cfg(cfg);
    jc.insert("audio_stream".into(), 0.into());
    jc.insert("engine_version".into(), ENGINE_VERSION.into());
    jc.insert("live".into(), true.into());
    let jid = format!("live-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    j.upsert_job(&jid, wav_path, "live", &jc, 0, None)?;
    j.set_state(&jid, "TRANSCRIBING", None, &[])?;
    Ok(jid)
}

pub fn resumable_jobs() -> Vec<JobRow> {
    journal()
        .list_jobs(Some(ACTIVE_STATES), 200)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| Path::new(&r.src_path).is_file())
        .collect()
}

pub fn history(limit: i64) -> Vec<JobRow> {
    journal().list_jobs(Some(&["DONE"]), limit).unwrap_or_default()
}

pub fn job(job_id: &str) -> Option<JobRow> {
    journal().job(job_id).ok().flatten()
}

pub fn job_progress(job_id: &str) -> f64 {
    let j = journal();
    let Some(row) = j.job(job_id).ok().flatten() else { return 0.0 };
    if row.state == "DONE" {
        return 1.0;
    }
    match row.total_samples {
        Some(t) if t > 0 => (j.done_samples(job_id) as f64 / t as f64).min(1.0),
        _ => 0.0,
    }
}

pub fn load_segments(job_id: &str) -> Vec<Segment> {
    journal().segments_with_words(job_id).unwrap_or_default()
}

pub fn delete_job(job_id: &str) -> Result<()> {
    journal().delete_job(job_id)
}

pub fn clear_history() -> usize {
    let rows = history(100_000);
    let j = journal();
    for r in &rows {
        let _ = j.delete_job(&r.id);
    }
    rows.len()
}

pub fn discard_job(job_id: &str) -> Result<()> {
    journal().delete_job(job_id)
}

pub fn export(job_id: &str, fmt: &str, path: &Path, segments: Option<&[Segment]>, layout: SubtitleLayout) -> Result<()> {
    let j = journal();
    let row = j.job(job_id)?.ok_or_else(|| anyhow!("Job inexistente."))?;
    let owned;
    let segs = match segments {
        Some(s) => s,
        None => {
            owned = j.segments_with_words(job_id)?;
            &owned
        }
    };
    let cfg = row.config();
    let created = chrono::DateTime::from_timestamp(row.created_at as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%dT%H:%M:%S").to_string())
        .unwrap_or_default();
    let lang = cfg
        .get("language")
        .filter(|v| v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
        .cloned()
        .unwrap_or_else(|| row.detected_language.clone().map(Value::String).unwrap_or(Value::Null));
    let meta = json!({
        "source": row.display_name,
        "duration_s": row.media_duration,
        "model": cfg.get("model_size").cloned().unwrap_or(Value::Null),
        "language": lang,
        "task": cfg.get("task").cloned().unwrap_or(Value::Null),
        "created_at": created,
        "generator": "WhisperDesk",
        "warnings": j.warnings(job_id),
    });
    export_segments(segs, fmt, path, meta.as_object(), layout)
}

// ---------------------------------------------------------------------------
/// Migração do histórico da versão antiga (~/.whisperdesk/history.db).
pub fn import_legacy_history() -> usize {
    if app_config::get_bool("legacy_history_imported", false) {
        return 0;
    }
    let src = paths::legacy_dir().join("history.db");
    if !src.is_file() {
        app_config::set_value("legacy_history_imported", true.into());
        return 0;
    }
    let rows: Vec<(i64, String, String, Option<String>, Option<String>, Option<f64>, Option<String>, Option<String>)> = (|| {
        let old = rusqlite::Connection::open_with_flags(&src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut st = old.prepare("SELECT id, filepath, filename, model, language, duration, created_at, segments_json FROM transcriptions ORDER BY id")?;
        let r = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)))?
            .collect::<rusqlite::Result<Vec<_>>>();
        r
    })()
    .unwrap_or_default();
    let mut imported = 0;
    let j = journal();
    for (id, filepath, filename, model, language, duration, created_at, segs_json) in rows {
        let jid = format!("legacy-{id}");
        if j.job(&jid).ok().flatten().is_some() {
            continue;
        }
        let Ok(segs) = serde_json::from_str::<Vec<Value>>(segs_json.as_deref().unwrap_or("[]")) else { continue };
        let ts = created_at
            .as_deref()
            .and_then(|c| chrono::NaiveDateTime::parse_from_str(&c.chars().take(19).collect::<String>(), "%Y-%m-%dT%H:%M:%S").ok())
            .and_then(|d| d.and_local_timezone(chrono::Local).single())
            .map(|d| d.timestamp() as f64)
            .unwrap_or_else(super::journal::now);
        let lang = language.filter(|l| !l.is_empty());
        let cfg = json!({"model_size": model, "language": lang, "task": "transcribe"});
        let res: Result<()> = (|| {
            j.conn.execute_batch("BEGIN IMMEDIATE")?;
            j.conn.execute(
                "INSERT INTO job(id, src_path, display_name, fingerprint, config_json, audio_stream,
                                 media_duration, detected_language, state, created_at, updated_at, finished_at)
                 VALUES (?,?,?,?,?,?,?,?,'DONE',?,?,?)",
                params![jid, filepath, filename, "legacy", pyjson::dumps(&cfg, false), -1, duration, lang, ts, ts, ts],
            )?;
            j.conn.execute(
                "INSERT INTO chunk(job_id, idx, start_sample, end_sample, pad_left, pad_right, state) VALUES (?,0,0,?,0,0,'done')",
                params![jid, (duration.unwrap_or(0.0) * 16000.0) as i64],
            )?;
            let mut seq = 0;
            for s in segs {
                let text = s.get("text").and_then(|t| t.as_str()).unwrap_or("").trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let f = |k: &str| s.get(k).and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|x| x.parse().ok()))).unwrap_or(0.0);
                j.conn.execute(
                    "INSERT INTO segment(job_id, chunk_idx, seq, start_ms, end_ms, text) VALUES (?,0,?,?,?,?)",
                    params![jid, seq, (f("start") * 1000.0) as i64, (f("end") * 1000.0) as i64, text],
                )?;
                seq += 1;
            }
            j.conn.execute_batch("COMMIT")?;
            Ok(())
        })();
        if res.is_err() {
            let _ = j.conn.execute_batch("ROLLBACK");
            continue;
        }
        imported += 1;
    }
    app_config::set_value("legacy_history_imported", true.into());
    imported
}

// ---------------------------------------------------------------------------
// Edição da transcrição e falantes

/// Salva o texto editado de um trecho e devolve o segmento atualizado (com palavras realinhadas).
pub fn edit_segment(job_id: &str, key: SegKey, text: &str) -> Result<Segment> {
    let j = journal();
    let (ci, sq) = key;
    let (s, e): (i64, i64) = j
        .conn
        .query_row("SELECT start_ms, end_ms FROM segment WHERE job_id=? AND chunk_idx=? AND seq=?", params![job_id, ci, sq], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?
        .ok_or_else(|| anyhow!("trecho inexistente: {key:?}"))?;
    let old = j.segment_words(job_id, key)?;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let words = realign_words(&old, &text, s, e);
    j.edit_segment(job_id, key, &text, &words, false)?;
    segment_of(&j, job_id, key)
}

pub fn restore_segment(job_id: &str, key: SegKey) -> Result<Option<Segment>> {
    let j = journal();
    if !j.restore_segment(job_id, key)? {
        return Ok(None);
    }
    Ok(Some(segment_of(&j, job_id, key)?))
}

fn segment_of(j: &Journal, job_id: &str, key: SegKey) -> Result<Segment> {
    let (ci, sq) = key;
    let mut seg = j.conn.query_row(
        "SELECT start_ms, end_ms, text, avg_logprob, speaker, orig_text, no_speech_prob FROM segment WHERE job_id=? AND chunk_idx=? AND seq=?",
        params![job_id, ci, sq],
        |r| {
            Ok(Segment {
                start_ms: r.get(0)?,
                end_ms: r.get(1)?,
                text: r.get(2)?,
                avg_logprob: r.get(3)?,
                speaker: r.get(4)?,
                edited: r.get::<_, Option<String>>(5)?.is_some(),
                no_speech_prob: r.get(6)?,
                key,
                ..Default::default()
            })
        },
    )?;
    seg.words = j.segment_words(job_id, key)?;
    seg.suggestion = j.suggestions(job_id)?.remove(&key);
    Ok(seg)
}

pub fn speakers(job_id: &str) -> Vec<String> {
    journal().speakers(job_id).unwrap_or_default()
}

pub fn rename_speaker(job_id: &str, old: &str, new: &str) -> usize {
    journal().rename_speaker(job_id, old, new).unwrap_or(0)
}

pub fn set_segment_speaker(job_id: &str, key: SegKey, speaker: Option<&str>) {
    let _ = journal().set_segment_speaker(job_id, key, speaker);
}

// ---------------------------------------------------------------------------
// Desfazer/refazer

pub use super::journal::SegSnapshot;

pub fn snapshot(job_id: &str, keys: &[SegKey]) -> Vec<SegSnapshot> {
    journal().snapshot_segments(job_id, keys).unwrap_or_default()
}

pub fn restore_snapshots(job_id: &str, snaps: &[SegSnapshot]) -> Result<()> {
    journal().restore_snapshots(job_id, snaps)
}

pub fn speaker_keys(job_id: &str, speaker: &str) -> Vec<SegKey> {
    journal().speaker_keys(job_id, speaker).unwrap_or_default()
}

pub fn pending_suggestion_keys(job_id: &str) -> Vec<SegKey> {
    journal().suggestions(job_id).map(|m| m.into_keys().collect()).unwrap_or_default()
}

pub fn is_diarized(job_id: &str) -> bool {
    job(job_id).map(|r| r.diarized).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Revisão contextual

pub fn suggestion_count(job_id: &str) -> usize {
    journal().suggestions(job_id).map(|s| s.len()).unwrap_or(0)
}

pub fn is_refined(job_id: &str) -> bool {
    job(job_id).map(|r| r.refined).unwrap_or(false)
}

pub fn accept_suggestion(job_id: &str, key: SegKey) -> Result<Option<Segment>> {
    let j = journal();
    if !j.resolve_suggestion(job_id, key, true)? {
        return Ok(None);
    }
    Ok(Some(segment_of(&j, job_id, key)?))
}

pub fn reject_suggestion(job_id: &str, key: SegKey) -> Result<Option<Segment>> {
    let j = journal();
    if !j.resolve_suggestion(job_id, key, false)? {
        return Ok(None);
    }
    Ok(Some(segment_of(&j, job_id, key)?))
}

fn resolve_all(job_id: &str, accept: bool) -> usize {
    let j = journal();
    let keys: Vec<SegKey> = j.suggestions(job_id).map(|m| m.into_keys().collect()).unwrap_or_default();
    keys.into_iter().filter(|k| j.resolve_suggestion(job_id, *k, accept).unwrap_or(false)).count()
}

pub fn accept_all_suggestions(job_id: &str) -> usize {
    resolve_all(job_id, true)
}

pub fn reject_all_suggestions(job_id: &str) -> usize {
    resolve_all(job_id, false)
}

#[allow(dead_code)]
fn _w(_: Word) {}
