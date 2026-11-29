//! Tipos compartilhados do pipeline: palavras, trechos (segmentos) e sugestões.

use serde::{Deserialize, Serialize};

/// Palavra compacta: (início ms, fim ms, texto com espaço inicial como no Whisper, probabilidade).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word(pub i64, pub i64, pub String, pub f64);

pub type SegKey = (i64, i64);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    pub text: String,
    pub words: Vec<Word>,
}

/// Trecho como a UI e os exportadores o veem.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    #[serde(default)]
    pub avg_logprob: Option<f64>,
    #[serde(default)]
    pub no_speech_prob: Option<f64>,
    #[serde(default)]
    pub compression_ratio: Option<f64>,
    #[serde(default)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub words: Vec<Word>,
    #[serde(default)]
    pub key: SegKey,
    #[serde(default)]
    pub edited: bool,
    #[serde(default)]
    pub suggestion: Option<Suggestion>,
}

/// Palavra "rica" usada durante o processamento de um chunk (antes de virar `Word`).
#[derive(Clone, Debug, PartialEq)]
pub struct RawWord {
    pub start_ms: i64,
    pub end_ms: i64,
    pub word: String,
    pub prob: f64,
}

/// Segmento produzido pelo decodificador, com tempos em segundos relativos ao áudio decodificado.
#[derive(Clone, Debug, Default)]
pub struct DecodedSegment {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub words: Vec<DecodedWord>,
    pub avg_logprob: f64,
    pub no_speech_prob: f64,
    pub compression_ratio: f64,
}

#[derive(Clone, Debug, Default)]
pub struct DecodedWord {
    pub start: f64,
    pub end: f64,
    pub word: String,
    pub probability: f64,
}

/// Segmento de trabalho de um chunk (ms globais, palavras ricas).
#[derive(Clone, Debug, Default)]
pub struct WorkSegment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub words: Vec<RawWord>,
    pub avg_logprob: Option<f64>,
    pub no_speech_prob: Option<f64>,
    pub compression_ratio: Option<f64>,
    pub speaker: Option<String>,
}

impl WorkSegment {
    pub fn compact_words(&self) -> Vec<Word> {
        self.words.iter().map(|w| Word(w.start_ms, w.end_ms, w.word.clone(), w.prob)).collect()
    }
}

pub fn join_words<'a, I: IntoIterator<Item = &'a str>>(words: I) -> String {
    let mut s = String::new();
    for w in words {
        s.push_str(w);
    }
    s.trim().to_string()
}
