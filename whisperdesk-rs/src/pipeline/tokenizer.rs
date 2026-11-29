//! Porte de `faster_whisper.tokenizer.Tokenizer` sobre o crate `tokenizers`.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{anyhow, bail, Result};

pub const TASKS: &[&str] = &["transcribe", "translate"];

pub const LANGUAGE_CODES: &[&str] = &[
    "af", "am", "ar", "as", "az", "ba", "be", "bg", "bn", "bo", "br", "bs", "ca", "cs", "cy", "da", "de", "el", "en",
    "es", "et", "eu", "fa", "fi", "fo", "fr", "gl", "gu", "ha", "haw", "he", "hi", "hr", "ht", "hu", "hy", "id", "is",
    "it", "ja", "jw", "ka", "kk", "km", "kn", "ko", "la", "lb", "ln", "lo", "lt", "lv", "mg", "mi", "mk", "ml", "mn",
    "mr", "ms", "mt", "my", "ne", "nl", "nn", "no", "oc", "pa", "pl", "ps", "pt", "ro", "ru", "sa", "sd", "si", "sk",
    "sl", "sn", "so", "sq", "sr", "su", "sv", "sw", "ta", "te", "tg", "th", "tk", "tl", "tr", "tt", "uk", "ur", "uz",
    "vi", "yi", "yo", "zh", "yue",
];

const PY_PUNCTUATION: &str = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~";

pub struct Tokenizer {
    hf: tokenizers::Tokenizer,
    pub multilingual: bool,
    pub task: Option<usize>,
    pub language: Option<usize>,
    pub language_code: String,
    pub transcribe: usize,
    pub translate: usize,
    pub sot: usize,
    pub sot_lm: usize,
    pub sot_prev: usize,
    pub eot: usize,
    pub no_timestamps: usize,
    pub no_speech: usize,
    non_speech: Vec<usize>,
}

pub fn load_hf(model_dir: &Path) -> Result<tokenizers::Tokenizer> {
    tokenizers::Tokenizer::from_file(model_dir.join("tokenizer.json")).map_err(|e| anyhow!("tokenizer.json: {e}"))
}

impl Tokenizer {
    pub fn new(hf: tokenizers::Tokenizer, multilingual: bool, task: &str, language: &str) -> Result<Self> {
        let id = |t: &str| hf.token_to_id(t).map(|v| v as usize);
        let req = |t: &str| id(t).ok_or_else(|| anyhow!("token ausente no tokenizer: {t}"));
        let (task_id, lang_id, code) = if multilingual {
            if !TASKS.contains(&task) {
                bail!("'{task}' is not a valid task (accepted tasks: {})", TASKS.join(", "));
            }
            if !LANGUAGE_CODES.contains(&language) {
                bail!("'{language}' is not a valid language code");
            }
            (id(&format!("<|{task}|>")), id(&format!("<|{language}|>")), language.to_string())
        } else {
            (None, None, "en".to_string())
        };
        let no_speech = id("<|nospeech|>").or_else(|| id("<|nocaptions|>")).unwrap_or(0);
        let mut t = Self {
            transcribe: req("<|transcribe|>").unwrap_or(0),
            translate: req("<|translate|>").unwrap_or(0),
            sot: req("<|startoftranscript|>")?,
            sot_lm: req("<|startoflm|>").unwrap_or(0),
            sot_prev: req("<|startofprev|>")?,
            eot: req("<|endoftext|>")?,
            no_timestamps: req("<|notimestamps|>")?,
            no_speech,
            hf,
            multilingual,
            task: task_id,
            language: lang_id,
            language_code: code,
            non_speech: Vec::new(),
        };
        t.non_speech = t.compute_non_speech();
        Ok(t)
    }

    pub fn timestamp_begin(&self) -> usize {
        self.no_timestamps + 1
    }

    pub fn sot_sequence(&self) -> Vec<usize> {
        let mut s = vec![self.sot];
        if let Some(l) = self.language {
            s.push(l);
        }
        if let Some(t) = self.task {
            s.push(t);
        }
        s
    }

    pub fn set_language_token(&mut self, token: &str) {
        if let Some(id) = self.hf.token_to_id(token) {
            self.language = Some(id as usize);
        }
        self.language_code = token.trim_start_matches("<|").trim_end_matches("|>").to_string();
    }

    pub fn token_to_id(&self, t: &str) -> Option<usize> {
        self.hf.token_to_id(t).map(|v| v as usize)
    }

    pub fn id_to_token(&self, id: usize) -> String {
        self.hf.id_to_token(id as u32).unwrap_or_default()
    }

    pub fn encode(&self, text: &str) -> Vec<usize> {
        match self.hf.encode(text, false) {
            Ok(e) => e.get_ids().iter().map(|&v| v as usize).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn raw_decode(&self, ids: &[usize]) -> String {
        let ids: Vec<u32> = ids.iter().map(|&v| v as u32).collect();
        self.hf.decode(&ids, true).unwrap_or_default()
    }

    pub fn decode(&self, tokens: &[usize]) -> String {
        let t: Vec<usize> = tokens.iter().copied().filter(|&t| t < self.eot).collect();
        self.raw_decode(&t)
    }

    pub fn decode_with_timestamps(&self, tokens: &[usize]) -> String {
        let tb = self.timestamp_begin();
        let mut out = String::new();
        let mut cur: Vec<usize> = Vec::new();
        for &t in tokens {
            if t >= tb {
                out.push_str(&self.raw_decode(&cur));
                cur.clear();
                out.push_str(&format!("<|{:.2}|>", (t - tb) as f64 * 0.02));
            } else {
                cur.push(t);
            }
        }
        out.push_str(&self.raw_decode(&cur));
        out
    }

    pub fn non_speech_tokens(&self) -> &[usize] {
        &self.non_speech
    }

    fn compute_non_speech(&self) -> Vec<usize> {
        let mut symbols: Vec<String> = "\"#()*+/:;<=>@[\\]^_`{|}~「」『』".chars().map(|c| c.to_string()).collect();
        symbols.extend("<< >> <<< >>> -- --- -( -[ (' (\" (( )) ((( ))) [[ ]] {{ }} ♪♪ ♪♪♪".split_whitespace().map(String::from));
        let misc: Vec<String> = "♩♪♫♬♭♮♯".chars().map(|c| c.to_string()).collect();
        let mut result = BTreeSet::new();
        if let Some(&t) = self.encode(" -").first() {
            result.insert(t);
        }
        if let Some(&t) = self.encode(" '").first() {
            result.insert(t);
        }
        for sym in symbols.iter().chain(misc.iter()) {
            let is_misc = misc.contains(sym);
            for toks in [self.encode(sym), self.encode(&format!(" {sym}"))] {
                if (toks.len() == 1 || is_misc) && !toks.is_empty() {
                    result.insert(toks[0]);
                }
            }
        }
        result.into_iter().collect()
    }

    pub fn split_to_word_tokens(&self, tokens: &[usize]) -> (Vec<String>, Vec<Vec<usize>>) {
        if matches!(self.language_code.as_str(), "zh" | "ja" | "th" | "lo" | "my" | "yue") {
            return self.split_tokens_on_unicode(tokens);
        }
        self.split_tokens_on_spaces(tokens)
    }

    pub fn split_tokens_on_unicode(&self, tokens: &[usize]) -> (Vec<String>, Vec<Vec<usize>>) {
        let full: Vec<char> = self.decode_with_timestamps(tokens).chars().collect();
        let rep = '\u{fffd}';
        let mut words = Vec::new();
        let mut word_tokens = Vec::new();
        let mut current: Vec<usize> = Vec::new();
        let mut offset = 0usize;
        for &t in tokens {
            current.push(t);
            let decoded = self.decode_with_timestamps(&current);
            let dchars: Vec<char> = decoded.chars().collect();
            let idx = dchars.iter().position(|&c| c == rep).map(|i| i + offset);
            let ok = match idx {
                None => true,
                Some(i) => i < full.len() && full[i] == rep,
            };
            if ok {
                offset += dchars.len();
                words.push(decoded);
                word_tokens.push(std::mem::take(&mut current));
            }
        }
        (words, word_tokens)
    }

    pub fn split_tokens_on_spaces(&self, tokens: &[usize]) -> (Vec<String>, Vec<Vec<usize>>) {
        let (subwords, subtoks) = self.split_tokens_on_unicode(tokens);
        let mut words: Vec<String> = Vec::new();
        let mut word_tokens: Vec<Vec<usize>> = Vec::new();
        for (sw, st) in subwords.into_iter().zip(subtoks) {
            let special = st[0] >= self.eot;
            let with_space = sw.starts_with(' ');
            let punctuation = PY_PUNCTUATION.contains(sw.trim());
            if special || with_space || punctuation || words.is_empty() {
                words.push(sw);
                word_tokens.push(st);
            } else {
                words.last_mut().unwrap().push_str(&sw);
                word_tokens.last_mut().unwrap().extend(st);
            }
        }
        (words, word_tokens)
    }

    /// `get_suppressed_tokens(tokenizer, [-1])`
    pub fn suppressed_tokens(&self) -> Vec<i32> {
        let mut s: BTreeSet<usize> = self.non_speech.iter().copied().collect();
        for t in [self.transcribe, self.translate, self.sot, self.sot_prev, self.sot_lm, self.no_speech] {
            s.insert(t);
        }
        s.into_iter().map(|v| v as i32).collect()
    }
}
