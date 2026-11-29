//! Revisão contextual dos trechos de baixa confiança.
//!
//! Depois da transcrição, os trechos com palavras em vermelho (probabilidade < LOW_WORD) são
//! retranscritos isoladamente, com folga de áudio dos dois lados e com o contexto da conversa:
//! `initial_prompt` (frases anteriores, sem as palavras duvidosas) e `hotwords` (termos que a própria
//! conversa já fixou com confiança). Só vira sugestão o que muda o texto e é claramente mais provável.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Result};
use once_cell::sync::Lazy;
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use super::journal::Journal;
use super::planner::read_wav;
use super::types::{DecodedSegment, Segment, Word};

pub const SR: i64 = 16_000;
pub const LOW_WORD: f64 = 0.50;
const SUSPECT_SEG_LOGPROB: f64 = -1.0;
const PAD_MS: i64 = 1500;
const OWN_SLACK_MS: i64 = 200;
const PROMPT_CHARS: usize = 240;
const MAX_HOTWORDS: usize = 24;
const MAX_SUSPECTS: usize = 600;
const MIN_GAIN: f64 = 0.10;
const MIN_NEW_MEAN: f64 = 0.60;

static RE_TOK: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^\w'-]").unwrap());

pub fn norm_tok(t: &str) -> String {
    let t: String = t.nfkc().collect::<String>().to_lowercase();
    RE_TOK.replace_all(&t, "").into_owned()
}

pub fn norm_text(text: &str) -> String {
    text.split_whitespace().map(norm_tok).filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn is_suspect(seg: &Segment) -> bool {
    if seg.edited || seg.words.is_empty() {
        return false;
    }
    if seg.words.iter().any(|w| w.3 < LOW_WORD) {
        return true;
    }
    seg.avg_logprob.map(|lp| lp < SUSPECT_SEG_LOGPROB).unwrap_or(false)
}

pub fn find_suspects(segs: &[Segment]) -> Vec<usize> {
    segs.iter().enumerate().filter(|(_, s)| is_suspect(s)).map(|(i, _)| i).take(MAX_SUSPECTS).collect()
}

fn words_text(words: &[Word]) -> String {
    words.iter().map(|w| w.2.as_str()).collect()
}

/// Frases anteriores ao trecho i, só com as palavras confiáveis, até `limit` caracteres.
pub fn context_prompt(segs: &[Segment], i: usize, limit: usize) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut size = 0;
    for s in segs[i.saturating_sub(8)..i].iter().rev() {
        let text = if !s.words.is_empty() {
            s.words.iter().filter(|w| w.3 >= LOW_WORD).map(|w| w.2.as_str()).collect::<String>().trim().to_string()
        } else {
            s.text.trim().to_string()
        };
        if text.is_empty() {
            continue;
        }
        size += text.chars().count() + 1;
        parts.push(text);
        if size >= limit {
            break;
        }
    }
    if parts.is_empty() {
        return None;
    }
    parts.reverse();
    let prompt = parts.join(" ");
    let chars: Vec<char> = prompt.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(limit)..].iter().collect();
    Some(tail.trim_start().to_string())
}

fn py_isupper(s: &str) -> bool {
    let mut cased = false;
    for c in s.chars() {
        if c.is_lowercase() {
            return false;
        }
        if c.is_uppercase() {
            cased = true;
        }
    }
    cased
}

/// Contador com a ordem de `Counter.most_common` (contagem desc, empate pela 1ª inserção).
#[derive(Default)]
struct Counter {
    order: Vec<String>,
    counts: HashMap<String, usize>,
}

impl Counter {
    fn add(&mut self, k: &str) {
        let e = self.counts.entry(k.to_string()).or_insert(0);
        if *e == 0 {
            self.order.push(k.to_string());
        }
        *e += 1;
    }
    fn most_common(&self) -> Vec<(String, usize)> {
        let mut v: Vec<(String, usize)> = self.order.iter().map(|k| (k.clone(), self.counts[k])).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v
    }
}

const STRIP: &[char] = &['.', ',', ';', ':', '!', '?', '…', '"', '\'', '(', ')', '[', ']', '«', '»', '“', '”'];

/// Vocabulário que a conversa já fixou com confiança: nomes próprios e termos longos recorrentes.
pub fn glossary(segs: &[Segment], limit: usize) -> Option<String> {
    let mut counts = Counter::default();
    let mut proper = Counter::default();
    for s in segs {
        for (k, w) in s.words.iter().enumerate() {
            if w.3 < 0.85 {
                continue;
            }
            let raw = w.2.trim().trim_matches(STRIP);
            if raw.chars().count() < 3 || !raw.chars().any(|c| c.is_alphabetic()) {
                continue;
            }
            let prev = if k > 0 { s.words[k - 1].2.trim() } else { "" };
            let sentence_start = k == 0 || prev.ends_with(['.', '!', '?', '…']);
            let first_upper = raw.chars().next().map(|c| c.is_uppercase()).unwrap_or(false);
            if first_upper && !sentence_start && !py_isupper(raw) {
                proper.add(raw);
            } else if raw.chars().count() >= 7 {
                counts.add(&raw.to_lowercase());
            }
        }
    }
    let mut terms: Vec<String> = proper.most_common().into_iter().map(|(t, _)| t).collect();
    let lower: std::collections::HashSet<String> = terms.iter().map(|t| t.to_lowercase()).collect();
    terms.extend(counts.most_common().into_iter().filter(|(t, n)| *n >= 2 && !lower.contains(t)).map(|(t, _)| t));
    terms.truncate(limit);
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

pub fn mean_prob(words: &[Word]) -> f64 {
    if words.is_empty() {
        0.0
    } else {
        words.iter().map(|w| w.3).sum::<f64>() / words.len() as f64
    }
}

pub fn low_count(words: &[Word]) -> usize {
    words.iter().filter(|w| w.3 < LOW_WORD).count()
}

fn py_round_ms(sec: f64) -> i64 {
    // round() do Python: meio para o par
    let x = sec * 1000.0;
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 {
        let t = x.trunc();
        if (t as i64) % 2 == 0 {
            t as i64
        } else {
            r as i64
        }
    } else {
        r as i64
    }
}

/// Palavras do candidato cujo ponto médio cai dentro do trecho original (tempo global).
pub fn owned_words(raw: &[DecodedSegment], window_start_ms: i64, seg_start_ms: i64, seg_end_ms: i64) -> Vec<Word> {
    let mut out = Vec::new();
    for s in raw {
        for w in &s.words {
            let a = window_start_ms + py_round_ms(w.start);
            let b = a.max(window_start_ms + py_round_ms(w.end));
            let mid = (a + b).div_euclid(2);
            if seg_start_ms - OWN_SLACK_MS <= mid && mid <= seg_end_ms + OWN_SLACK_MS {
                out.push(Word(a, b, w.word.clone(), w.probability));
            }
        }
    }
    out
}

/// Melhor candidato que muda o texto e é claramente mais confiável que o original, ou None.
pub fn choose(original: &[Word], candidates: &[Vec<Word>], prompt: Option<&str>) -> Option<Vec<Word>> {
    let orig_text = norm_text(&words_text(original));
    let orig_mean = mean_prob(original);
    let orig_low = low_count(original);
    let n_orig = original.len().max(1);
    let norm_prompt = norm_text(prompt.unwrap_or(""));
    let mut best: Option<&Vec<Word>> = None;
    let mut best_mean = -1.0;
    for cand in candidates {
        if cand.is_empty() {
            continue;
        }
        let text = norm_text(&words_text(cand));
        if text.is_empty() || text == orig_text {
            continue;
        }
        let ratio = cand.len() as f64 / n_orig as f64;
        if !(0.5..=2.0).contains(&ratio) {
            continue;
        }
        let toks: Vec<&str> = text.split(' ').collect();
        if toks.len() >= 3 && !norm_prompt.is_empty() && norm_prompt.contains(&text) {
            continue;
        }
        let uniq: std::collections::HashSet<&&str> = toks.iter().collect();
        if toks.len() >= 6 && uniq.len() <= toks.len() / 3 {
            continue;
        }
        let m = mean_prob(cand);
        if m < MIN_NEW_MEAN || m < orig_mean + MIN_GAIN || low_count(cand) > orig_low {
            continue;
        }
        if m > best_mean {
            best = Some(cand);
            best_mean = m;
        }
    }
    best.cloned()
}

// ---------- difflib.SequenceMatcher (sem junk, autojunk=False) ----------
fn longest_match(a: &[String], b2j: &HashMap<&str, Vec<usize>>, alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
    let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0);
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for i in alo..ahi {
        let mut new: HashMap<usize, usize> = HashMap::new();
        if let Some(js) = b2j.get(a[i].as_str()) {
            for &j in js {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = if j > 0 { j2len.get(&(j - 1)).copied().unwrap_or(0) } else { 0 } + 1;
                new.insert(j, k);
                if k > bestsize {
                    besti = i + 1 - k;
                    bestj = j + 1 - k;
                    bestsize = k;
                }
            }
        }
        j2len = new;
    }
    (besti, bestj, bestsize)
}

pub fn opcodes(a: &[String], b: &[String]) -> Vec<(&'static str, usize, usize, usize, usize)> {
    let mut b2j: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, x) in b.iter().enumerate() {
        b2j.entry(x.as_str()).or_default().push(j);
    }
    let mut queue = vec![(0, a.len(), 0, b.len())];
    let mut blocks = Vec::new();
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest_match(a, &b2j, alo, ahi, blo, bhi);
        if k > 0 {
            blocks.push((i, j, k));
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
    }
    blocks.sort();
    let mut merged: Vec<(usize, usize, usize)> = Vec::new();
    for (i, j, k) in blocks {
        if let Some(last) = merged.last_mut() {
            if last.0 + last.2 == i && last.1 + last.2 == j {
                last.2 += k;
                continue;
            }
        }
        merged.push((i, j, k));
    }
    merged.push((a.len(), b.len(), 0));
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    for (ai, bj, size) in merged {
        let tag = if i < ai && j < bj {
            "replace"
        } else if i < ai {
            "delete"
        } else if j < bj {
            "insert"
        } else {
            ""
        };
        if !tag.is_empty() {
            out.push((tag, i, ai, j, bj));
        }
        i = ai + size;
        j = bj + size;
        if size > 0 {
            out.push(("equal", ai, i, bj, j));
        }
    }
    out
}

/// Índices (nas palavras da sugestão) do que difere do original — para destacar na interface.
pub fn changed_tokens(original_text: &str, suggestion_text: &str) -> Vec<usize> {
    let a: Vec<String> = original_text.split_whitespace().map(norm_tok).collect();
    let b: Vec<String> = suggestion_text.split_whitespace().map(norm_tok).collect();
    let mut out = Vec::new();
    for (tag, _i1, _i2, j1, j2) in opcodes(&a, &b) {
        if tag == "replace" || tag == "insert" {
            out.extend(j1..j2);
        }
    }
    out
}

pub struct Cancelled;

/// Gera as sugestões de um job. `decode(audio, prompt, hotwords) -> segmentos`.
/// Retorna quantas sugestões foram gravadas.
pub fn refine_job(
    j: &Journal,
    job_id: &str,
    wav_path: &Path,
    mut decode: impl FnMut(&[f32], Option<&str>, Option<&str>) -> Result<Vec<DecodedSegment>>,
    mut on_progress: impl FnMut(f64),
    cancel: &AtomicBool,
) -> Result<usize> {
    let segs = j.segments_with_words(job_id)?;
    let resolved = j.resolved_suggestion_keys(job_id)?;
    let suspects: Vec<usize> = find_suspects(&segs).into_iter().filter(|i| !resolved.contains(&segs[*i].key)).collect();
    j.clear_pending_suggestions(job_id)?;
    let hot = glossary(&segs, MAX_HOTWORDS);
    let total_ms = {
        let r = hound::WavReader::open(wav_path)?;
        r.duration() as i64 * 1000 / r.spec().sample_rate as i64
    };
    let mut found = Vec::new();
    for (n, &i) in suspects.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            bail!(super::CANCELLED);
        }
        let s = &segs[i];
        let a_ms = (s.start_ms - PAD_MS).max(0);
        let b_ms = (s.end_ms + PAD_MS).min(total_ms);
        let audio = read_wav(wav_path, a_ms * SR / 1000, b_ms * SR / 1000)?;
        if (audio.len() as i64) < SR / 4 {
            continue;
        }
        let prompt = context_prompt(&segs, i, PROMPT_CHARS);
        let mut candidates: Vec<Vec<Word>> = Vec::new();
        let mut tried: Vec<(Option<String>, Option<String>)> = Vec::new();
        let orig_norm = norm_text(&words_text(&s.words));
        let attempts = [(prompt.clone(), hot.clone()), (prompt.clone(), None), (None, hot.clone())];
        for (p, h) in attempts {
            if tried.contains(&(p.clone(), h.clone())) || (p.is_none() && h.is_none()) {
                continue;
            }
            tried.push((p.clone(), h.clone()));
            let raw = decode(&audio, p.as_deref(), h.as_deref())?;
            let cand = owned_words(&raw, a_ms, s.start_ms, s.end_ms);
            let confirmed = candidates.is_empty() && norm_text(&words_text(&cand)) == orig_norm;
            let clear = choose(&s.words, std::slice::from_ref(&cand), prompt.as_deref()).is_some() && mean_prob(&cand) >= 0.85;
            candidates.push(cand);
            if confirmed || clear {
                break;
            }
        }
        if let Some(best) = choose(&s.words, &candidates, prompt.as_deref()) {
            let text = words_text(&best).trim().to_string();
            found.push((s.key, text, best.clone(), mean_prob(&s.words), mean_prob(&best)));
        }
        on_progress((n + 1) as f64 / suspects.len().max(1) as f64);
    }
    j.add_suggestions(job_id, &found)?;
    j.update_fields(job_id, &[("refined", 1i64.into())])?;
    Ok(found.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_tokens_marks_replacements() {
        assert_eq!(changed_tokens("o gato preto", "o rato preto"), vec![1]);
        assert_eq!(changed_tokens("a b", "a b c"), vec![2]);
    }
}
