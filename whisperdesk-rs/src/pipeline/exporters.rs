//! Exportação SRT/VTT/TXT/JSON/CSV (Markdown e DOCX em [`super::document`]) com regras ergonômicas de legendagem e escrita atômica em streaming.

use std::io::{BufWriter, Write};
use std::path::Path;

use serde_json::{json, Map, Value};

use super::segmenter::{ends_with_any, CLAUSE_END, SENTENCE_END};
use super::types::Segment;

const MAX_LINE: usize = 42;
const MAX_DUR_MS: i64 = 7000;
const MIN_DUR_MS: i64 = 833;
const MAX_CPS: f64 = 20.0;
const MIN_GAP_MS: i64 = 80;
const PAUSE_SPLIT_MS: i64 = 700;

#[derive(Clone, Debug)]
pub struct Cue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub lines: Vec<String>,
    pub speaker: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FlatWord {
    pub start_ms: i64,
    pub end_ms: i64,
    pub word: String,
    pub speaker: Option<String>,
}

fn clen(s: &str) -> usize {
    s.chars().count()
}

pub fn fmt_ts(ms: i64, sep: char) -> String {
    let ms = ms.max(0);
    let h = ms / 3_600_000;
    let r = ms % 3_600_000;
    let m = r / 60_000;
    let r = r % 60_000;
    let s = r / 1000;
    let ms = r % 1000;
    format!("{h:02}:{m:02}:{s:02}{sep}{ms:03}")
}

/// HH:MM:SS (ou MM:SS abaixo de 1 h) para exibição.
pub fn fmt_short(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    let h = s / 3600;
    let r = s % 3600;
    let m = r / 60;
    let s = r % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Quebra em até 2 linhas de ≤ MAX_LINE sem partir palavras; None se impossível.
fn wrap(text: &str) -> Option<Vec<String>> {
    if clen(text) <= MAX_LINE {
        return Some(vec![text.to_string()]);
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut best: Option<Vec<String>> = None;
    let mut best_score: Option<i64> = None;
    let mut ends: Vec<char> = CLAUSE_END.to_vec();
    ends.extend_from_slice(SENTENCE_END);
    for i in 1..words.len() {
        let a = words[..i].join(" ");
        let b = words[i..].join(" ");
        let (la, lb) = (clen(&a), clen(&b));
        if la > MAX_LINE || lb > MAX_LINE {
            continue;
        }
        let mut score = (la as i64 - lb as i64).abs();
        if ends_with_any(&a, &ends) {
            score -= 15;
        }
        if clen(words[i - 1]) <= 2 {
            score += 20; // não deixa "de", "a", "o" pendurado no fim da linha
        }
        score += if la <= lb { 0 } else { 3 }; // leve preferência por pirâmide invertida
        if best_score.map(|bs| score < bs).unwrap_or(true) {
            best = Some(vec![a, b]);
            best_score = Some(score);
        }
    }
    best
}

/// Último recurso (uma única "palavra" > 84 caracteres, ex.: URL): quebra por largura.
fn hard_wrap(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for w in text.split_whitespace() {
        let mut w: Vec<char> = w.chars().collect();
        while w.len() > MAX_LINE {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            lines.push(w[..MAX_LINE].iter().collect());
            w = w[MAX_LINE..].to_vec();
        }
        let ws: String = w.iter().collect();
        if !cur.is_empty() && clen(&cur) + 1 + ws.chars().count() > MAX_LINE {
            lines.push(std::mem::replace(&mut cur, ws));
        } else {
            cur = format!("{cur} {ws}").trim().to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() {
        vec![text.to_string()]
    } else {
        lines
    }
}

fn text_of(ws: &[FlatWord]) -> String {
    ws.iter().map(|w| w.word.as_str()).collect::<String>().trim().to_string()
}

pub fn build_cues<I: IntoIterator<Item = FlatWord>>(words: I) -> Vec<Cue> {
    let mut cues: Vec<Cue> = Vec::new();
    let mut cur: Vec<FlatWord> = Vec::new();

    fn flush(cur: &mut Vec<FlatWord>, cues: &mut Vec<Cue>) {
        if !cur.is_empty() {
            let t = text_of(cur);
            let lines = wrap(&t).unwrap_or_else(|| hard_wrap(&t));
            cues.push(Cue { start_ms: cur[0].start_ms, end_ms: cur.last().unwrap().end_ms, lines, speaker: cur[0].speaker.clone() });
            cur.clear();
        }
    }

    for w in words {
        if w.word.trim().is_empty() {
            continue;
        }
        if !cur.is_empty() {
            let last = cur.last().unwrap();
            let gap = w.start_ms - last.end_ms;
            let mut cand_text: String = cur.iter().map(|x| x.word.as_str()).collect();
            cand_text.push_str(&w.word);
            let cand_text = cand_text.trim().to_string();
            let dur = w.end_ms - cur[0].start_ms;
            let too_long = dur > MAX_DUR_MS || wrap(&cand_text).is_none();
            let cl = clen(&cand_text);
            let too_fast = dur > 0 && cl as f64 / (dur as f64 / 1000.0) > MAX_CPS * 1.5 && cl > MAX_LINE;
            let speaker_change = w.speaker != last.speaker;
            let sentence_break = ends_with_any(last.word.trim_end(), SENTENCE_END) && clen(&text_of(&cur)) as f64 >= MAX_LINE as f64 * 0.6;
            if gap >= PAUSE_SPLIT_MS || too_long || too_fast || speaker_change || sentence_break {
                flush(&mut cur, &mut cues);
            }
        }
        cur.push(w);
    }
    flush(&mut cur, &mut cues);

    // Ajuste temporal: duração mínima, CPS e intervalo sem sobreposição.
    let n = cues.len();
    for i in 0..n {
        let nxt = if i + 1 < n { Some(cues[i + 1].start_ms) } else { None };
        let c = &mut cues[i];
        let chars: usize = c.lines.iter().map(|l| clen(l)).sum();
        let wanted = MIN_DUR_MS.max((chars as f64 / MAX_CPS * 1000.0) as i64);
        let mut end = c.end_ms.max(c.start_ms + wanted).min(c.start_ms + MAX_DUR_MS);
        end = end.max(c.end_ms); // nunca termina antes da última palavra...
        if let Some(nx) = nxt {
            end = end.min(nx - MIN_GAP_MS); // ...exceto para não sobrepor a próxima
        }
        c.end_ms = end.max(c.start_ms + 1);
    }
    cues
}

fn vtt_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace("-->", "→")
}

pub fn to_srt(cues: &[Cue]) -> String {
    let mut out = String::new();
    for (i, c) in cues.iter().enumerate() {
        let mut lines = c.lines.clone();
        if let Some(sp) = &c.speaker {
            lines[0] = format!("[{sp}] {}", lines[0]);
        }
        out.push_str(&format!("{}\n{} --> {}\n{}\n\n", i + 1, fmt_ts(c.start_ms, ','), fmt_ts(c.end_ms, ','), lines.join("\n")));
    }
    out
}

pub fn to_vtt(cues: &[Cue]) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for c in cues {
        let mut body = c.lines.iter().map(|l| vtt_escape(l)).collect::<Vec<_>>().join("\n");
        if let Some(sp) = &c.speaker {
            body = format!("<v {}>{}", vtt_escape(sp), body);
        }
        out.push_str(&format!("{} --> {}\n{}\n\n", fmt_ts(c.start_ms, '.'), fmt_ts(c.end_ms, '.'), body));
    }
    out
}

pub fn to_txt(segments: &[Segment], timestamps: bool) -> String {
    let mut out = String::new();
    for s in segments {
        if timestamps {
            let ts = fmt_ts(s.start_ms, '.');
            out.push_str(&format!("[{}] ", &ts[..ts.len() - 4]));
        }
        if let Some(sp) = s.speaker.as_deref().filter(|x| !x.is_empty()) {
            out.push_str(&format!("{sp}: "));
        }
        out.push_str(&s.text);
        out.push('\n');
    }
    out
}

fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// round() do Python para exibição em CSV/JSON (4 casas, sem zeros à direita).
pub fn py_round4(v: f64) -> Value {
    let r = (v * 10000.0).round() / 10000.0;
    json!(r)
}

fn py_float_str(v: f64) -> String {
    let r = (v * 10000.0).round() / 10000.0;
    if r == r.trunc() {
        format!("{:.1}", r)
    } else {
        format!("{}", r)
    }
}

pub fn to_csv(segments: &[Segment]) -> String {
    let mut out = String::from("start,end,start_ms,end_ms,speaker,text,avg_logprob\n");
    for s in segments {
        let row = [
            fmt_ts(s.start_ms, '.'),
            fmt_ts(s.end_ms, '.'),
            s.start_ms.to_string(),
            s.end_ms.to_string(),
            s.speaker.clone().unwrap_or_default(),
            s.text.clone(),
            s.avg_logprob.map(py_float_str).unwrap_or_default(),
        ];
        out.push_str(&row.iter().map(|x| csv_field(x)).collect::<Vec<_>>().join(","));
        out.push('\n');
    }
    out
}

fn write_json<W: Write>(f: &mut W, metadata: &Map<String, Value>, segments: &[Segment]) -> std::io::Result<()> {
    f.write_all(b"{\"schema_version\": 1, \"metadata\": ")?;
    f.write_all(super::pyjson::dumps_unicode(&Value::Object(metadata.clone())).as_bytes())?;
    f.write_all(b", \"segments\": [\n")?;
    for (i, s) in segments.iter().enumerate() {
        if i > 0 {
            f.write_all(b",\n")?;
        }
        let mut item = Map::new();
        item.insert("start_ms".into(), json!(s.start_ms));
        item.insert("end_ms".into(), json!(s.end_ms));
        item.insert("text".into(), json!(s.text));
        if let Some(sp) = &s.speaker {
            item.insert("speaker".into(), json!(sp));
        }
        if let Some(lp) = s.avg_logprob {
            item.insert("avg_logprob".into(), json!(lp));
        }
        if let Some(ns) = s.no_speech_prob {
            item.insert("no_speech_prob".into(), json!(ns));
        }
        let words: Vec<Value> =
            s.words.iter().map(|w| json!({"w": w.2, "s": w.0, "e": w.1, "p": py_round4(w.3)})).collect();
        item.insert("words".into(), Value::Array(words));
        f.write_all(super::pyjson::dumps_unicode(&Value::Object(item)).as_bytes())?;
    }
    f.write_all(b"\n]}\n")?;
    Ok(())
}

/// Escreve num temporário no MESMO diretório, fsync, e troca atomicamente.
pub fn atomic_write<F>(path: &Path, writer: F) -> std::io::Result<()>
where
    F: FnOnce(&mut BufWriter<std::fs::File>) -> std::io::Result<()>,
{
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| ".".into());
    std::fs::create_dir_all(&dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let res = (|| {
        let file = std::fs::File::create(&tmp)?;
        let mut w = BufWriter::new(file);
        writer(&mut w)?;
        w.flush()?;
        let file = w.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Formatos públicos: chave -> (rótulo, extensão)
pub const EXPORT_FORMATS: &[(&str, &str, &str)] = &[
    ("srt", "SubRip (.srt)", ".srt"),
    ("vtt", "WebVTT (.vtt)", ".vtt"),
    ("txt", "Texto (.txt)", ".txt"),
    ("txt_ts", "Texto com tempos (.txt)", ".txt"),
    ("json", "JSON com palavras (.json)", ".json"),
    ("csv", "CSV (.csv)", ".csv"),
    ("md", "Markdown (.md)", ".md"),
    ("docx", "Word (.docx)", ".docx"),
];

pub fn words_flat(segments: &[Segment]) -> Vec<FlatWord> {
    let mut out = Vec::new();
    for s in segments {
        let sp = s.speaker.clone();
        if s.words.is_empty() {
            // segmento sem palavras (importado): uma pseudo-palavra por segmento
            out.push(FlatWord { start_ms: s.start_ms, end_ms: s.end_ms, word: format!(" {}", s.text), speaker: sp });
            continue;
        }
        for w in &s.words {
            out.push(FlatWord { start_ms: w.0, end_ms: w.1, word: w.2.clone(), speaker: sp.clone() });
        }
    }
    out
}

/// segments em ordem temporal.
pub fn export_segments(segments: &[Segment], fmt: &str, path: &Path, metadata: Option<&Map<String, Value>>) -> anyhow::Result<()> {
    match fmt {
        "srt" => {
            let cues = build_cues(words_flat(segments));
            atomic_write(path, |f| f.write_all(to_srt(&cues).as_bytes()))?;
        }
        "vtt" => {
            let cues = build_cues(words_flat(segments));
            atomic_write(path, |f| f.write_all(to_vtt(&cues).as_bytes()))?;
        }
        "txt" => atomic_write(path, |f| f.write_all(to_txt(segments, false).as_bytes()))?,
        "txt_ts" => atomic_write(path, |f| f.write_all(to_txt(segments, true).as_bytes()))?,
        "csv" => atomic_write(path, |f| {
            f.write_all("\u{feff}".as_bytes())?; // Excel reconhece UTF-8 com BOM
            f.write_all(to_csv(segments).as_bytes())
        })?,
        "json" => {
            let empty = Map::new();
            let meta = metadata.unwrap_or(&empty);
            atomic_write(path, |f| write_json(f, meta, segments))?;
        }
        "md" => {
            let empty = Map::new();
            let md = super::document::to_markdown(segments, metadata.unwrap_or(&empty));
            atomic_write(path, |f| f.write_all(md.as_bytes()))?;
        }
        "docx" => {
            let empty = Map::new();
            let mut buf = std::io::Cursor::new(Vec::new());
            super::document::write_docx(&mut buf, segments, metadata.unwrap_or(&empty))?;
            atomic_write(path, |f| f.write_all(buf.get_ref()))?;
        }
        _ => anyhow::bail!("Formato desconhecido: {fmt}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_formats() {
        assert_eq!(fmt_ts(3_723_004, ','), "01:02:03,004");
        assert_eq!(fmt_short(65_000), "01:05");
        assert_eq!(fmt_short(3_665_000), "1:01:05");
    }

    #[test]
    fn wraps_two_lines() {
        let t = "este é um texto razoavelmente comprido para caber em duas linhas de legenda";
        let lines = wrap(t).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.chars().count() <= MAX_LINE));
    }
}
