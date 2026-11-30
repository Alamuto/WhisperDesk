//! Vocabulário do usuário: nomes, siglas e termos técnicos que o Whisper deve reconhecer.
//!
//! Vai para o decodificador como `hotwords` (antes do `<|startoftranscript|>`, como no faster-whisper),
//! na transcrição de arquivos, no modo ao vivo e no refinamento, onde vem antes do glossário automático.
//! O texto digitado é livre; aqui ele vira uma lista limpa, sem repetições.

use serde_json::{Map, Value};

/// Chave na configuração.
pub const KEY: &str = "vocabulary";
/// Teto de caracteres do texto digitado (o prompt do Whisper comporta ~220 tokens).
pub const MAX_CHARS: usize = 600;
const MAX_TERMS: usize = 60;

/// Separa por vírgula, ponto e vírgula ou quebra de linha, tira espaços e repetições (sem diferenciar
/// maiúsculas) e mantém a ordem em que o usuário escreveu.
pub fn terms(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split([',', ';', '\n', '\r']) {
        let t = raw.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches('.').trim_end().to_string();
        if t.is_empty() || out.iter().any(|o| o.to_lowercase() == t.to_lowercase()) {
            continue;
        }
        out.push(t);
        if out.len() == MAX_TERMS {
            break;
        }
    }
    out
}

/// Texto das hotwords para o decodificador, ou `None` sem vocabulário.
pub fn hotwords_from_text(text: &str) -> Option<String> {
    sentence(&terms(text))
}

/// A lista termina em ponto final: o Whisper imita a pontuação do prompt, e uma lista sem ponto fazia o
/// `large-v3-turbo` emendar frases ("semestre O engenheiro") e o `base` cair no fallback de temperatura
/// (3,7x mais lento num áudio de teste; 1,5x com o ponto).
fn sentence(terms: &[String]) -> Option<String> {
    (!terms.is_empty()).then(|| format!("{}.", terms.join(", ")))
}

/// Hotwords da configuração de um job.
pub fn hotwords(cfg: &Map<String, Value>) -> Option<String> {
    cfg.get(KEY).and_then(|v| v.as_str()).and_then(hotwords_from_text)
}

/// Junta o vocabulário do usuário (primeiro) com os termos do glossário automático, sem repetir termos
/// que o usuário já escreveu, até `limit` termos no total.
pub fn merge(user: Option<&str>, auto: &[String], limit: usize) -> Option<String> {
    let mut all = user.map(terms).unwrap_or_default();
    all.truncate(limit);
    for a in auto {
        if all.len() >= limit {
            break;
        }
        if !all.iter().any(|u| u.to_lowercase() == a.to_lowercase()) {
            all.push(a.clone());
        }
    }
    sentence(&all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_trims_and_dedupes() {
        assert_eq!(terms(" Kubernetes,  gRPC ;\nAna  Lúcia\r\n, kubernetes,,  "), vec!["Kubernetes", "gRPC", "Ana Lúcia"]);
        assert!(terms(" , ;\n . ").is_empty());
        assert_eq!(terms("Node.js, verba federal. "), vec!["Node.js", "verba federal"]);
        assert_eq!(hotwords_from_text("PostgreSQL;  Redis"), Some("PostgreSQL, Redis.".into()));
        assert_eq!(hotwords_from_text("   "), None);
    }

    #[test]
    fn caps_number_of_terms() {
        let many: Vec<String> = (0..100).map(|i| format!("t{i}")).collect();
        let t = terms(&many.join(","));
        assert_eq!(t.len(), MAX_TERMS);
        assert_eq!(t[0], "t0");
    }

    #[test]
    fn reads_config() {
        let cfg = json!({"vocabulary": "WhisperDesk, CTranslate2"}).as_object().unwrap().clone();
        assert_eq!(hotwords(&cfg), Some("WhisperDesk, CTranslate2.".into()));
        let empty = json!({"vocabulary": null}).as_object().unwrap().clone();
        assert_eq!(hotwords(&empty), None);
        assert_eq!(hotwords(&Map::new()), None);
    }

    #[test]
    fn merge_puts_user_first_without_duplicates() {
        let auto = vec!["Maria".to_string(), "kubernetes".to_string(), "Brasília".to_string()];
        assert_eq!(merge(Some("Kubernetes, gRPC"), &auto, 4), Some("Kubernetes, gRPC, Maria, Brasília.".into()));
        assert_eq!(merge(Some("a, b, c"), &auto, 2), Some("a, b.".into()));
        assert_eq!(merge(None, &auto, 2), Some("Maria, kubernetes.".into()));
        assert_eq!(merge(Some(" "), &[], 5), None);
    }
}
