//! Re-segmentação por frases a partir dos timestamps de palavras.
//!
//! O pipeline batched devolve segmentos de até 30 s; para leitura, navegação e TXT, dividimos em frases
//! (pontuação final ou pausa longa), sem alterar nenhum timestamp de palavra.

use super::types::{RawWord, WorkSegment};

pub const SENTENCE_END: &[char] = &['.', '?', '!', '…', '。', '？', '！'];
pub const CLAUSE_END: &[char] = &[',', ';', ':', '—', '，', '、'];
const PAUSE_SPLIT_MS: i64 = 1000;
const MIN_SENTENCE_MS: i64 = 1200;
const SOFT_MAX_MS: i64 = 12_000;
const HARD_MAX_MS: i64 = 20_000;

pub fn ends_with_any(s: &str, set: &[char]) -> bool {
    s.chars().last().map(|c| set.contains(&c)).unwrap_or(false)
}

fn make(base: &WorkSegment, words: Vec<RawWord>) -> WorkSegment {
    let start = words[0].start_ms;
    let end = words.last().unwrap().end_ms.max(start + 1);
    let text: String = words.iter().map(|w| w.word.as_str()).collect::<String>().trim().to_string();
    WorkSegment { start_ms: start, end_ms: end, text, words, ..base.clone() }
}

pub fn resegment(segments: Vec<WorkSegment>) -> Vec<WorkSegment> {
    let mut out = Vec::new();
    for s in segments {
        if s.words.len() < 2 {
            out.push(s);
            continue;
        }
        let mut cur: Vec<RawWord> = vec![s.words[0].clone()];
        for w in &s.words[1..] {
            let prev = cur.last().unwrap();
            let dur = prev.end_ms - cur[0].start_ms;
            let gap = w.start_ms - prev.end_ms;
            let p = prev.word.trim_end();
            let split = gap >= PAUSE_SPLIT_MS
                || (ends_with_any(p, SENTENCE_END) && dur >= MIN_SENTENCE_MS)
                || (ends_with_any(p, CLAUSE_END) && dur >= SOFT_MAX_MS)
                || dur >= HARD_MAX_MS;
            if split {
                out.push(make(&s, std::mem::take(&mut cur)));
            }
            cur.push(w.clone());
        }
        if !cur.is_empty() {
            out.push(make(&s, cur));
        }
    }
    out.into_iter().filter(|x| !x.text.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: i64, e: i64, t: &str) -> RawWord {
        RawWord { start_ms: s, end_ms: e, word: t.into(), prob: 0.9 }
    }

    #[test]
    fn splits_on_sentence_end_and_pause() {
        let seg = WorkSegment {
            start_ms: 0,
            end_ms: 5000,
            text: String::new(),
            words: vec![w(0, 700, " Olá"), w(700, 1500, " mundo."), w(1500, 2000, " Outra"), w(3500, 4000, " pausa")],
            ..Default::default()
        };
        let out = resegment(vec![seg]);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].text, "Olá mundo.");
        assert_eq!(out[1].text, "Outra");
    }
}
