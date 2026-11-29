//! Pós-filtro determinístico contra alucinações típicas do Whisper.

use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

use super::types::{RawWord, WorkSegment};

/// Frases clássicas que o Whisper gera em silêncio/música (vindas de dados de treino de legendas).
/// Só são descartadas quando o segmento também tem sinal de não-fala ou baixa confiança.
const KNOWN_PHRASES: &[&str] = &[
    "legendas pela comunidade amara.org",
    "transcrição e legendas pela comunidade amara.org",
    "obrigado por assistir",
    "obrigada por assistir",
    "inscrevase no canal",
    "inscreva-se no canal",
    "se inscreva no canal",
    "tchau tchau",
    "amém",
    "não se esqueça de se inscrever no canal",
    "subtitles by the amara.org community",
    "thank you for watching",
    "thanks for watching",
    "please subscribe",
    "like and subscribe",
    "subtítulos realizados por la comunidad de amara.org",
    "subtitulado por la comunidad de amara.org",
    "gracias por ver el video",
    "sous-titres réalisés par la communauté d'amara.org",
    "sous-titrage st' 501",
    "untertitel im auftrag des zdf für funk 2017",
    "untertitel der amara.org-community",
    "продолжение следует",
    "субтитры сделал dimatorzok",
    "ご視聴ありがとうございました",
];

/// Idiomas sem espaço entre palavras: o Whisper emite subpalavras e repetições legítimas são comuns.
const NO_SPACE_LANGS: &[&str] = &["ja", "zh", "yue", "th", "lo", "km", "my", "bo"];

static RE_STRIP: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^\w\s.'-]").unwrap());
static RE_WS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());

pub fn norm(text: &str) -> String {
    let t: String = text.nfkc().collect::<String>().to_lowercase();
    let t = RE_STRIP.replace_all(&t, "");
    let t = RE_WS.replace_all(&t, " ");
    t.trim_matches(|c| c == ' ' || c == '.' || c == '-').to_string()
}

static KNOWN: Lazy<HashSet<String>> = Lazy::new(|| KNOWN_PHRASES.iter().map(|p| norm(p)).collect());

/// Opera sobre PALAVRAS (preserva timestamps): 'a b a b a b a b a b' -> 'a b a b a b'.
fn collapse_word_repeats(mut words: Vec<RawWord>, max_repeats: usize, max_n: usize) -> Vec<RawWord> {
    for n in 1..=max_n {
        if words.len() < n * (max_repeats + 1) {
            break;
        }
        let keys: Vec<String> = words.iter().map(|w| norm(&w.word)).collect();
        let mut out = Vec::with_capacity(words.len());
        let mut i = 0;
        while i < words.len() {
            let gram_end = (i + n).min(words.len());
            let gram = &keys[i..gram_end];
            let mut reps = 1;
            if gram.len() == n && gram.iter().any(|k| !k.is_empty()) {
                loop {
                    let a = i + reps * n;
                    let b = (i + (reps + 1) * n).min(keys.len());
                    if a >= keys.len() || &keys[a..b] != gram {
                        break;
                    }
                    reps += 1;
                }
            }
            if reps > max_repeats {
                out.extend_from_slice(&words[i..i + n * max_repeats]);
                i += reps * n;
            } else {
                out.push(words[i].clone());
                i += 1;
            }
        }
        words = out;
    }
    words
}

pub fn clean_segments(segments: Vec<WorkSegment>, language: Option<&str>) -> Vec<WorkSegment> {
    let no_space = NO_SPACE_LANGS.contains(&language.unwrap_or(""));
    let max_repeats = if no_space { 6 } else { 3 };
    let max_cps = if no_space { 60.0 } else { 30.0 };
    let mut cleaned = Vec::new();
    let mut run_key: Option<String> = None;
    let mut run_len = 0;
    for mut s in segments {
        let key = norm(&s.text);
        if key.is_empty() {
            continue;
        }
        let dur_ms = s.end_ms - s.start_ms;
        let nsp = s.no_speech_prob.unwrap_or(0.0);
        let lp = s.avg_logprob.unwrap_or(0.0);
        let cr = s.compression_ratio.unwrap_or(0.0);
        let key_len = key.chars().count();

        // 1) Frase conhecida de alucinação em região provável de não-fala.
        if KNOWN.contains(&key) && (nsp > 0.3 || lp < -0.7) {
            continue;
        }
        // 2) Alta compressão + baixa confiança = loop de decodificação.
        if cr > 2.4 && lp < -0.8 {
            continue;
        }
        // 3) Duração degenerada ou taxa de fala fisicamente impossível.
        if dur_ms <= 0 || (key_len > 8 && key_len as f64 / (dur_ms as f64 / 1000.0) > max_cps) {
            continue;
        }
        // 4) Mesmo texto repetido em segmentos consecutivos: mantém no máximo 2.
        if run_key.as_deref() == Some(key.as_str()) {
            run_len += 1;
            if run_len > 2 {
                continue;
            }
        } else {
            run_key = Some(key.clone());
            run_len = 1;
        }

        if !s.words.is_empty() {
            let before = s.words.len();
            let kept = collapse_word_repeats(std::mem::take(&mut s.words), max_repeats, 8);
            if kept.len() != before {
                if kept.is_empty() {
                    continue;
                }
                s.text = kept.iter().map(|w| w.word.as_str()).collect::<String>().trim().to_string();
                s.start_ms = kept[0].start_ms;
                s.end_ms = kept.last().unwrap().end_ms;
            }
            s.words = kept;
        }
        cleaned.push(s);
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_repeats() {
        let words: Vec<RawWord> = (0..10)
            .map(|i| RawWord { start_ms: i * 100, end_ms: i * 100 + 90, word: if i % 2 == 0 { " a".into() } else { " b".into() }, prob: 0.9 })
            .collect();
        let out = collapse_word_repeats(words, 3, 8);
        assert_eq!(out.len(), 6);
    }

    #[test]
    fn drops_known_phrase_in_silence() {
        let s = WorkSegment {
            start_ms: 0,
            end_ms: 2000,
            text: "Obrigado por assistir!".into(),
            no_speech_prob: Some(0.5),
            avg_logprob: Some(-0.2),
            ..Default::default()
        };
        assert!(clean_segments(vec![s], Some("pt")).is_empty());
    }
}
