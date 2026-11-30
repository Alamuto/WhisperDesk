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
use super::types::{DecodedWord, Segment, Word};
use super::whisper::WindowDecode;

pub const SR: i64 = 16_000;
pub const LOW_WORD: f64 = 0.50;
const SUSPECT_SEG_LOGPROB: f64 = -1.0;
const PAD_MS: i64 = 1500;
const OWN_SLACK_MS: i64 = 200;
const MAX_WINDOW_MS: i64 = 30_000;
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
    let terms = glossary_terms(segs, limit);
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

/// Os termos do [`glossary`], em ordem de relevância.
pub fn glossary_terms(segs: &[Segment], limit: usize) -> Vec<String> {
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
    terms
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
pub fn owned_words(words: &[DecodedWord], window_start_ms: i64, seg_start_ms: i64, seg_end_ms: i64) -> Vec<Word> {
    let mut out = Vec::new();
    for w in words {
        let a = window_start_ms + py_round_ms(w.start);
        let b = a.max(window_start_ms + py_round_ms(w.end));
        let mid = (a + b).div_euclid(2);
        if seg_start_ms - OWN_SLACK_MS <= mid && mid <= seg_end_ms + OWN_SLACK_MS {
            out.push(Word(a, b, w.word.clone(), w.probability));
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
    backend: &mut dyn RefineBackend,
    vocabulary: Option<&str>,
    on_progress: impl FnMut(f64),
    cancel: &AtomicBool,
) -> Result<usize> {
    let segs = j.segments_with_words(job_id)?;
    let resolved = j.resolved_suggestion_keys(job_id)?;
    j.clear_pending_suggestions(job_id)?;
    let found = refine_segments(&segs, |k| resolved.contains(k), wav_path, backend, vocabulary, on_progress, cancel)?;
    j.add_suggestions(job_id, &found)?;
    j.update_fields(job_id, &[("refined", 1i64.into())])?;
    Ok(found.len())
}

pub type Found = (super::types::SegKey, String, Vec<Word>, f64, f64);

/// Backend da revisão em lote: o `Engine` no worker, um falso nos testes.
pub trait RefineBackend {
    /// Quantas janelas cabem num lote agora (pode cair depois de um OOM).
    fn batch_size(&self) -> usize;
    /// Passa as janelas pelo encoder; a saída fica guardada para os `decode` seguintes.
    fn encode(&mut self, audios: &[&[f32]]) -> Result<()>;
    /// Uma decodificação por janela do último `encode`, cada uma com o seu `(contexto, hotwords)`.
    fn decode(&mut self, prompts: &[(Option<&str>, Option<&str>)]) -> Result<Vec<WindowDecode>>;
    /// Erro recuperável (falta de memória, falha da GPU)? true ⇒ o lote é refeito, talvez menor.
    fn recover(&mut self, e: &anyhow::Error) -> bool;
}

type Attempt = (Option<String>, Option<String>);

/// Suspeitos vizinhos que cabem numa mesma janela do encoder (≤ 30 s). O encoder custa o mesmo para
/// 8 s ou 30 s de áudio (a entrada é sempre completada até 30 s), então agrupar é o que barateia.
struct Item {
    /// índices em `segs`, em ordem de tempo
    segs: Vec<usize>,
    a_ms: i64,
    b_ms: i64,
    /// contexto do primeiro trecho: o prompt da decodificação; os demais têm o próprio áudio anterior
    /// dentro da janela
    prompt: Option<String>,
    /// contexto de cada trecho, para o filtro de eco do `choose`
    own_prompts: Vec<Option<String>>,
    attempts: Vec<Attempt>,
    /// candidatos por trecho
    candidates: Vec<Vec<Vec<Word>>>,
    done: Vec<bool>,
}

impl Item {
    fn finished(&self) -> bool {
        self.done.iter().all(|&d| d)
    }
    fn reset(&mut self) {
        self.candidates.iter_mut().for_each(|c| c.clear());
        self.done.iter_mut().for_each(|d| *d = false);
    }
}

/// Janela de decodificação do trecho: folga de PAD_MS dos dois lados, no máximo 30 s (o encoder do
/// Whisper não enxerga além disso).
pub fn window_ms(s: &Segment, total_ms: i64) -> (i64, i64) {
    let len = (s.end_ms - s.start_ms).max(0);
    if len >= MAX_WINDOW_MS {
        let a = s.start_ms.max(0);
        return (a, (a + MAX_WINDOW_MS).min(total_ms));
    }
    let pad = PAD_MS.min((MAX_WINDOW_MS - len) / 2);
    ((s.start_ms - pad).max(0), (s.end_ms + pad).min(total_ms))
}

/// Candidato de uma decodificação: vazio se o modelo diz que não há fala ou se entrou em laço.
fn candidate(d: &WindowDecode, a_ms: i64, s: &Segment) -> Vec<Word> {
    if d.no_speech_prob > 0.6 && d.avg_logprob < -1.0 {
        return Vec::new();
    }
    if d.compression_ratio > 2.4 {
        return Vec::new();
    }
    owned_words(&d.words, a_ms, s.start_ms, s.end_ms)
}

/// Gera as sugestões. Os trechos duvidosos são decodificados em lotes: cada lote passa uma vez pelo
/// encoder e cada rodada de prompts (contexto + glossário, só contexto, só glossário) é uma única
/// decodificação em lote sobre essa mesma saída. Um trecho sai das rodadas assim que é confirmado
/// (o modelo repete o original) ou tem um candidato claramente melhor.
pub fn refine_segments(
    segs: &[Segment],
    is_resolved: impl Fn(&super::types::SegKey) -> bool,
    wav_path: &Path,
    backend: &mut dyn RefineBackend,
    vocabulary: Option<&str>,
    mut on_progress: impl FnMut(f64),
    cancel: &AtomicBool,
) -> Result<Vec<Found>> {
    let suspects: Vec<usize> = find_suspects(segs).into_iter().filter(|i| !is_resolved(&segs[*i].key)).collect();
    // O vocabulário do usuário vem antes do glossário automático; sem ele, o glossário fica como sempre foi.
    let hot = match vocabulary {
        Some(v) => super::vocabulary::merge(Some(v), &glossary_terms(segs, MAX_HOTWORDS), MAX_HOTWORDS),
        None => glossary(segs, MAX_HOTWORDS),
    };
    let total_ms = {
        let r = hound::WavReader::open(wav_path)?;
        r.duration() as i64 * 1000 / r.spec().sample_rate as i64
    };
    let mut groups: Vec<(Vec<usize>, i64, i64)> = Vec::new();
    for &i in &suspects {
        let (a_ms, b_ms) = window_ms(&segs[i], total_ms);
        if (b_ms - a_ms) * SR / 1000 < SR / 4 {
            continue;
        }
        match groups.last_mut() {
            Some(g) if b_ms.max(g.2) - g.1 <= MAX_WINDOW_MS && a_ms >= g.1 => {
                g.0.push(i);
                g.2 = g.2.max(b_ms);
            }
            _ => groups.push((vec![i], a_ms, b_ms)),
        }
    }
    let mut items: Vec<Item> = Vec::new();
    for (members, a_ms, b_ms) in groups {
        let prompt = context_prompt(segs, members[0], PROMPT_CHARS);
        let mut attempts: Vec<Attempt> = Vec::new();
        for a in [(prompt.clone(), hot.clone()), (prompt.clone(), None), (None, hot.clone())] {
            if (a.0.is_some() || a.1.is_some()) && !attempts.contains(&a) {
                attempts.push(a);
            }
        }
        if attempts.is_empty() {
            continue;
        }
        let n = members.len();
        let own_prompts = members.iter().map(|&i| context_prompt(segs, i, PROMPT_CHARS)).collect();
        items.push(Item { segs: members, a_ms, b_ms, prompt, own_prompts, attempts, candidates: vec![Vec::new(); n], done: vec![false; n] });
    }
    // Lotes uniformes: o CTranslate2 exige prompts do mesmo formato no lote. Com contexto primeiro, do
    // mais longo ao mais curto (o lote é igualado pelo mais curto, então vizinhos parecidos perdem pouco).
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&k| {
        let p = &items[k].prompt;
        (p.is_none(), std::cmp::Reverse(p.as_ref().map(|p| p.chars().count()).unwrap_or(0)))
    });
    let total = order.len();
    let mut pos = 0;
    while pos < total {
        if cancel.load(Ordering::Relaxed) {
            bail!(super::CANCELLED);
        }
        let shape = items[order[pos]].prompt.is_some();
        let mut end = (pos + backend.batch_size().max(1)).min(total);
        if let Some(k) = (pos..end).find(|&k| items[order[k]].prompt.is_some() != shape) {
            end = k;
        }
        let batch: Vec<usize> = order[pos..end].to_vec();
        match refine_batch(&mut items, &batch, segs, wav_path, backend, cancel) {
            Ok(()) => {
                pos = end;
                on_progress(pos as f64 / total as f64);
            }
            Err(e) if !e.to_string().contains(super::CANCELLED) && backend.recover(&e) => {
                for &k in &batch {
                    items[k].reset();
                }
            }
            Err(e) => return Err(e),
        }
    }
    let mut found = Vec::new();
    for it in &items {
        for (n, &si) in it.segs.iter().enumerate() {
            let s = &segs[si];
            if let Some(best) = choose(&s.words, &it.candidates[n], it.own_prompts[n].as_deref()) {
                let text = words_text(&best).trim().to_string();
                found.push((s.key, text, best.clone(), mean_prob(&s.words), mean_prob(&best)));
            }
        }
    }
    found.sort_by_key(|f| f.0);
    Ok(found)
}

fn refine_batch(
    items: &mut [Item],
    batch: &[usize],
    segs: &[Segment],
    wav_path: &Path,
    backend: &mut dyn RefineBackend,
    cancel: &AtomicBool,
) -> Result<()> {
    let audios: Vec<Vec<f32>> = batch
        .iter()
        .map(|&k| read_wav(wav_path, items[k].a_ms * SR / 1000, items[k].b_ms * SR / 1000))
        .collect::<Result<_>>()?;
    let refs: Vec<&[f32]> = audios.iter().map(|a| a.as_slice()).collect();
    backend.encode(&refs)?;
    let rounds = batch.iter().map(|&k| items[k].attempts.len()).max().unwrap_or(0);
    for r in 0..rounds {
        let active: Vec<bool> = batch.iter().map(|&k| !items[k].finished() && r < items[k].attempts.len()).collect();
        let Some(first) = active.iter().position(|&a| a) else { break };
        if cancel.load(Ordering::Relaxed) {
            bail!(super::CANCELLED);
        }
        // quem já terminou decodifica o prompt de um vizinho ativo (mesmo formato) e é ignorado:
        // na GPU o lote anda junto, então isso custa quase nada
        let filler = items[batch[first]].attempts[r].clone();
        let prompts: Vec<Attempt> =
            batch.iter().zip(&active).map(|(&k, &a)| if a { items[k].attempts[r].clone() } else { filler.clone() }).collect();
        let prefs: Vec<(Option<&str>, Option<&str>)> = prompts.iter().map(|(p, h)| (p.as_deref(), h.as_deref())).collect();
        let out = backend.decode(&prefs)?;
        for (n, &k) in batch.iter().enumerate() {
            if !active[n] {
                continue;
            }
            let it = &mut items[k];
            for (m, &si) in it.segs.iter().enumerate() {
                if it.done[m] {
                    continue;
                }
                let s = &segs[si];
                let cand = candidate(&out[n], it.a_ms, s);
                let confirmed = it.candidates[m].is_empty() && norm_text(&words_text(&cand)) == norm_text(&words_text(&s.words));
                let clear = mean_prob(&cand) >= 0.85 && choose(&s.words, std::slice::from_ref(&cand), it.own_prompts[m].as_deref()).is_some();
                it.candidates[m].push(cand);
                if confirmed || clear {
                    it.done[m] = true;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_tokens_marks_replacements() {
        assert_eq!(changed_tokens("o gato preto", "o rato preto"), vec![1]);
        assert_eq!(changed_tokens("a b", "a b c"), vec![2]);
    }

    // ---------- refine_segments com um backend falso ----------
    // O WAV de teste guarda o tempo em cada amostra (tique de 100 ms), então o falso sabe onde cada
    // janela começa e devolve as palavras "verdadeiras" que caem nela.

    fn word(t: i64, text: &str, p: f64) -> Word {
        Word(t, t + 900, format!(" {text}"), p)
    }

    /// 6 frases contíguas de 5 s (0–30 s) e uma isolada em 100 s; `low` = trechos com palavra fraca.
    fn fixture(low: &[usize]) -> Vec<Segment> {
        let mut starts: Vec<i64> = (0..6).map(|i| i * 5000).collect();
        starts.push(100_000);
        starts
            .iter()
            .enumerate()
            .map(|(i, &t0)| {
                let p = if low.contains(&i) { 0.3 } else { 0.95 };
                let words = vec![
                    word(t0, "fala", 0.95),
                    word(t0 + 1000, "de", 0.95),
                    word(t0 + 2000, "Lisboa", 0.95),
                    word(t0 + 3000, if i == 2 { "rato" } else { "tudo" }, p),
                    word(t0 + 4000, "bem.", 0.95),
                ];
                Segment {
                    start_ms: t0,
                    end_ms: t0 + 4900,
                    text: words.iter().map(|w| w.2.as_str()).collect(),
                    words,
                    key: (0, i as i64),
                    ..Default::default()
                }
            })
            .collect()
    }

    fn tick_wav(secs: i64) -> std::path::PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("wd-refine-{}-{}.wav", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let spec = hound::WavSpec { channels: 1, sample_rate: 16_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&p, spec).unwrap();
        for i in 0..secs * SR {
            w.write_sample((i / 1600) as i16).unwrap();
        }
        w.finalize().unwrap();
        p
    }

    struct Fake {
        truth: Vec<Word>,
        cap: usize,
        windows: Vec<(i64, i64)>,
        encodes: usize,
        decodes: Vec<Vec<(bool, bool)>>,
        fail_once: bool,
    }

    impl Fake {
        fn new(segs: &[Segment], cap: usize) -> Self {
            // a "verdade": igual ao original, menos o "rato" do trecho 2, que vira "gato" confiante
            let truth = segs
                .iter()
                .flat_map(|s| {
                    s.words.iter().map(|w| {
                        if w.2 == " rato" {
                            Word(w.0, w.1, " gato".into(), 0.97)
                        } else {
                            Word(w.0, w.1, w.2.clone(), 0.95)
                        }
                    })
                })
                .collect();
            Self { truth, cap, windows: Vec::new(), encodes: 0, decodes: Vec::new(), fail_once: false }
        }
    }

    impl RefineBackend for Fake {
        fn batch_size(&self) -> usize {
            self.cap
        }
        fn encode(&mut self, audios: &[&[f32]]) -> Result<()> {
            self.encodes += 1;
            self.windows = audios.iter().map(|a| ((a[0] * 32768.0).round() as i64 * 100, a.len() as i64 * 1000 / SR)).collect();
            Ok(())
        }
        fn decode(&mut self, prompts: &[(Option<&str>, Option<&str>)]) -> Result<Vec<WindowDecode>> {
            assert_eq!(prompts.len(), self.windows.len());
            if self.fail_once {
                self.fail_once = false;
                bail!("CUDA failed with error out of memory");
            }
            self.decodes.push(prompts.iter().map(|(p, h)| (p.is_some(), h.is_some())).collect());
            Ok(self
                .windows
                .iter()
                .map(|&(a, len)| WindowDecode {
                    words: self
                        .truth
                        .iter()
                        .filter(|w| w.0 >= a && w.1 <= a + len)
                        .map(|w| DecodedWord {
                            start: (w.0 - a) as f64 / 1000.0,
                            end: (w.1 - a) as f64 / 1000.0,
                            word: w.2.clone(),
                            probability: w.3,
                        })
                        .collect(),
                    avg_logprob: -0.2,
                    no_speech_prob: 0.0,
                    compression_ratio: 1.2,
                })
                .collect())
        }
        fn recover(&mut self, e: &anyhow::Error) -> bool {
            if e.to_string().contains("out of memory") && self.cap > 1 {
                self.cap = 1;
                return true;
            }
            false
        }
    }

    fn run(segs: &[Segment], fake: &mut Fake) -> Vec<Found> {
        let wav = tick_wav(110);
        let out = refine_segments(segs, |_| false, &wav, fake, None, |_| {}, &AtomicBool::new(false)).unwrap();
        let _ = std::fs::remove_file(&wav);
        out
    }

    #[test]
    fn neighbours_share_one_window_and_stop_early() {
        let segs = fixture(&[1, 2, 6]);
        let mut fake = Fake::new(&segs, 10);
        let found = run(&segs, &mut fake);
        // 1 e 2 numa só janela (3,5–16,4 s), 6 sozinho: um encode com 2 janelas
        assert_eq!(fake.encodes, 1);
        assert_eq!(fake.windows.len(), 2);
        let mut starts: Vec<i64> = fake.windows.iter().map(|w| w.0).collect();
        starts.sort();
        assert_eq!(starts, vec![3500, 98_500]);
        // todos resolvidos na 1ª rodada (1 e 6 confirmados, 2 com candidato claro)
        assert_eq!(fake.decodes.len(), 1);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, (0, 2));
        assert_eq!(found[0].1, "fala de Lisboa gato bem.");
        // as palavras sugeridas estão no tempo global, não no da janela
        assert_eq!(found[0].2[3].0, 13_000);
    }

    #[test]
    fn batches_never_mix_prompt_shapes() {
        // o trecho 0 não tem contexto: o grupo [0,1,2] decodifica sem contexto, o 6 com
        let segs = fixture(&[0, 1, 2, 6]);
        let mut fake = Fake::new(&segs, 10);
        let found = run(&segs, &mut fake);
        assert_eq!(fake.encodes, 2);
        for d in &fake.decodes {
            assert!(d.iter().all(|x| x.0 == d[0].0), "lote misturou formatos: {d:?}");
        }
        assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), vec![(0, 2)]);
    }

    #[test]
    fn out_of_memory_retries_with_smaller_batches() {
        let segs = fixture(&[1, 2, 6]);
        let mut fake = Fake::new(&segs, 10);
        fake.fail_once = true;
        let found = run(&segs, &mut fake);
        // 1 encode perdido + 2 lotes de 1 janela
        assert_eq!(fake.encodes, 3);
        assert_eq!(fake.cap, 1);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, "fala de Lisboa gato bem.");
    }

    #[test]
    fn window_never_exceeds_encoder_span() {
        let s = Segment { start_ms: 10_000, end_ms: 38_000, ..Default::default() };
        let (a, b) = window_ms(&s, 60_000);
        assert!(b - a <= MAX_WINDOW_MS && a <= 10_000 && b >= 38_000);
        let s = Segment { start_ms: 5_000, end_ms: 50_000, ..Default::default() };
        assert_eq!(window_ms(&s, 60_000), (5_000, 35_000));
    }
}
