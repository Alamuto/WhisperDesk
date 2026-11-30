//! Exportação SRT/VTT/TXT/JSON/CSV (Markdown e DOCX em [`super::document`]) com regras ergonômicas de legendagem e escrita atômica em streaming.

use std::io::{BufWriter, Write};
use std::path::Path;

use serde_json::{json, Map, Value};

use super::segmenter::{ends_with_any, CLAUSE_END, SENTENCE_END};
use super::types::Segment;

const MAX_DUR_MS: i64 = 7000;
const MIN_DUR_MS: i64 = 833;
const MAX_CPS: f64 = 20.0;
const MIN_GAP_MS: i64 = 80;
const PAUSE_SPLIT_MS: i64 = 700;

/// Formato das legendas (SRT/VTT): caracteres por linha e linhas por legenda.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubtitleLayout {
    pub max_line: usize,
    pub max_lines: usize,
}

impl Default for SubtitleLayout {
    /// O padrão de legendagem de TV e streaming: até 2 linhas de 42 caracteres.
    fn default() -> Self {
        Self { max_line: 42, max_lines: 2 }
    }
}

impl SubtitleLayout {
    /// Vídeo vertical (Reels, Shorts, TikTok): uma linha curta, que cabe na tela estreita.
    pub const VERTICAL: Self = Self { max_line: 30, max_lines: 1 };
    pub const KEY_MAX_LINE: &'static str = "subtitle_max_line";
    pub const KEY_LINES: &'static str = "subtitle_lines";
    pub const LINE_RANGE: std::ops::RangeInclusive<usize> = 16..=80;

    pub fn new(max_line: usize, max_lines: usize) -> Self {
        Self { max_line: max_line.clamp(*Self::LINE_RANGE.start(), *Self::LINE_RANGE.end()), max_lines: max_lines.clamp(1, 2) }
    }

    /// Da configuração; o que faltar ou vier inválido fica no padrão.
    pub fn from_config(cfg: &Map<String, Value>) -> Self {
        let d = Self::default();
        let get = |k: &str, def: usize| cfg.get(k).and_then(|v| v.as_u64()).map(|v| v as usize).unwrap_or(def);
        Self::new(get(Self::KEY_MAX_LINE, d.max_line), get(Self::KEY_LINES, d.max_lines))
    }
}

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

/// Quebra em até `max_lines` linhas de ≤ `max_line` sem partir palavras; None se impossível.
fn wrap(text: &str, lay: SubtitleLayout) -> Option<Vec<String>> {
    let max_line = lay.max_line;
    if clen(text) <= max_line {
        return Some(vec![text.to_string()]);
    }
    if lay.max_lines < 2 {
        return None;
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
        if la > max_line || lb > max_line {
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

/// Último recurso (uma única "palavra" maior que a legenda, ex.: URL): quebra por largura.
fn hard_wrap(text: &str, max_line: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for w in text.split_whitespace() {
        let mut w: Vec<char> = w.chars().collect();
        while w.len() > max_line {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            lines.push(w[..max_line].iter().collect());
            w = w[max_line..].to_vec();
        }
        let ws: String = w.iter().collect();
        if !cur.is_empty() && clen(&cur) + 1 + ws.chars().count() > max_line {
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

pub fn build_cues<I: IntoIterator<Item = FlatWord>>(words: I, lay: SubtitleLayout) -> Vec<Cue> {
    let mut cues: Vec<Cue> = Vec::new();
    let mut cur: Vec<FlatWord> = Vec::new();
    let max_line = lay.max_line;

    let flush = |cur: &mut Vec<FlatWord>, cues: &mut Vec<Cue>| {
        if !cur.is_empty() {
            let t = text_of(cur);
            let lines = wrap(&t, lay).unwrap_or_else(|| hard_wrap(&t, max_line));
            cues.push(Cue { start_ms: cur[0].start_ms, end_ms: cur.last().unwrap().end_ms, lines, speaker: cur[0].speaker.clone() });
            cur.clear();
        }
    };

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
            let too_long = dur > MAX_DUR_MS || wrap(&cand_text, lay).is_none();
            let cl = clen(&cand_text);
            let too_fast = dur > 0 && cl as f64 / (dur as f64 / 1000.0) > MAX_CPS * 1.5 && cl > max_line;
            let speaker_change = w.speaker != last.speaker;
            let sentence_break = ends_with_any(last.word.trim_end(), SENTENCE_END) && clen(&text_of(&cur)) as f64 >= max_line as f64 * 0.6;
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
pub fn export_segments(
    segments: &[Segment],
    fmt: &str,
    path: &Path,
    metadata: Option<&Map<String, Value>>,
    layout: SubtitleLayout,
) -> anyhow::Result<()> {
    match fmt {
        "srt" => {
            let cues = build_cues(words_flat(segments), layout);
            atomic_write(path, |f| f.write_all(to_srt(&cues).as_bytes()))?;
        }
        "vtt" => {
            let cues = build_cues(words_flat(segments), layout);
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
        let lay = SubtitleLayout::default();
        let lines = wrap(t, lay).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.chars().count() <= lay.max_line));
        assert!(wrap(t, SubtitleLayout::VERTICAL).is_none());
    }

    fn words(text: &str, ms_per_word: i64) -> Vec<FlatWord> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, w)| FlatWord { start_ms: i as i64 * ms_per_word, end_ms: (i as i64 + 1) * ms_per_word - 20, word: format!(" {w}"), speaker: None })
            .collect()
    }

    #[test]
    fn layout_limits_every_cue() {
        let text = "Hoje vamos falar sobre o orçamento da obra, sobre a estação de tratamento e sobre a parceria com a prefeitura, que foi assinada no mês passado depois de muita conversa.";
        for lay in [SubtitleLayout::default(), SubtitleLayout::VERTICAL, SubtitleLayout::new(20, 2)] {
            let cues = build_cues(words(text, 300), lay);
            assert!(!cues.is_empty());
            for c in &cues {
                assert!(c.lines.len() <= lay.max_lines, "{lay:?}: {:?}", c.lines);
                assert!(c.lines.iter().all(|l| l.chars().count() <= lay.max_line), "{lay:?}: {:?}", c.lines);
            }
            let joined: Vec<String> = cues.iter().map(|c| c.lines.join(" ")).collect();
            assert_eq!(joined.join(" "), text, "nenhuma palavra se perde");
        }
        assert!(build_cues(words(text, 300), SubtitleLayout::VERTICAL).len() > build_cues(words(text, 300), SubtitleLayout::default()).len());
    }

    #[test]
    fn layout_from_config_clamps() {
        let cfg = json!({"subtitle_max_line": 5, "subtitle_lines": 9}).as_object().unwrap().clone();
        assert_eq!(SubtitleLayout::from_config(&cfg), SubtitleLayout { max_line: 16, max_lines: 2 });
        let cfg = json!({"subtitle_max_line": "x"}).as_object().unwrap().clone();
        assert_eq!(SubtitleLayout::from_config(&cfg), SubtitleLayout::default());
        assert_eq!(SubtitleLayout::from_config(&Map::new()), SubtitleLayout::default());
    }

    #[test]
    fn long_url_is_hard_wrapped() {
        let url = "https://example.com/um/caminho/muito/comprido/que/nao/cabe/em/linha/nenhuma";
        let lines = hard_wrap(url, 30);
        assert!(lines.iter().all(|l| l.chars().count() <= 30));
        assert_eq!(lines.concat(), url);
    }
}
