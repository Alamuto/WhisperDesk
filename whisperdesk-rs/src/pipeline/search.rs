//! Busca no texto: sem diferenciar maiúsculas nem acentos ("acao" acha "Ação"), devolvendo as posições no
//! texto original para destacar. Usada na busca da transcrição aberta e na busca do histórico, que varre o
//! texto de todas as transcrições concluídas numa conexão só de leitura (fora da thread da interface).

use std::collections::HashMap;
use std::path::Path;

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// Caracteres de contexto de cada lado do trecho encontrado.
const SNIPPET_CONTEXT: usize = 36;

/// Forma de comparação: minúsculas, sem acentos.
pub fn fold(text: &str) -> String {
    folded_map(text).0
}

/// O texto dobrado e, para cada caractere dobrado, (byte no dobrado, início e fim do caractere original).
fn folded_map(text: &str) -> (String, Vec<(usize, usize, usize)>) {
    let mut out = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.len());
    let mut buf = [0u8; 4];
    for (b, c) in text.char_indices() {
        let end = b + c.len_utf8();
        if c.is_ascii() {
            map.push((out.len(), b, end));
            out.push(c.to_ascii_lowercase());
            continue;
        }
        for d in c.encode_utf8(&mut buf).nfd().filter(|d| !is_combining_mark(*d)) {
            for l in d.to_lowercase() {
                map.push((out.len(), b, end));
                out.push(l);
            }
        }
    }
    (out, map)
}

/// Todas as ocorrências de `query` em `text` (sem maiúsculas/acentos), como intervalos de bytes do original.
pub fn find_all(text: &str, query: &str) -> Vec<(usize, usize)> {
    find_folded(text, &fold(query.trim()), false)
}

/// `q` já dobrada; `first_only` para na primeira ocorrência.
fn find_folded(text: &str, q: &str, first_only: bool) -> Vec<(usize, usize)> {
    if q.is_empty() {
        return Vec::new();
    }
    // caminho rápido (o caso comum em inglês e boa parte do texto): ASCII dobra só com minúsculas e os
    // índices do texto dobrado são os do original
    if text.is_ascii() {
        let f = text.to_ascii_lowercase();
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(i) = f[from..].find(q) {
            out.push((from + i, from + i + q.len()));
            if first_only {
                break;
            }
            from += i + q.len();
        }
        return out;
    }
    let (f, map) = folded_map(text);
    let orig = |fb: usize| map.partition_point(|m| m.0 < fb);
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut from = 0;
    while let Some(i) = f[from..].find(q) {
        let (fa, fb) = (from + i, from + i + q.len());
        let (ia, ib) = (orig(fa), orig(fb) - 1);
        let (a, b) = (map[ia].1, map[ib].2);
        // um caractere original pode virar vários dobrados; não repete o mesmo intervalo
        if out.last().is_none_or(|&(_, pb)| a >= pb) {
            out.push((a, b));
            if first_only {
                break;
            }
        }
        from = fb;
    }
    out
}

pub fn contains(text: &str, query: &str) -> bool {
    !find_folded(text, &fold(query.trim()), true).is_empty()
}

/// Ocorrências de uma busca numa transcrição do histórico.
#[derive(Clone, Debug, PartialEq)]
pub struct TextHit {
    /// Trechos (segmentos) com a busca.
    pub count: usize,
    /// O primeiro trecho encontrado, encurtado em volta da ocorrência.
    pub snippet: String,
    pub start_ms: i64,
}

/// Recorta `text` em volta de `a..b` (bytes), com reticências onde cortar.
fn snippet(text: &str, a: usize, b: usize) -> String {
    let before: Vec<char> = text[..a].chars().collect();
    let after: Vec<char> = text[b..].chars().collect();
    let lead = before.len().saturating_sub(SNIPPET_CONTEXT);
    let mut s = String::new();
    if lead > 0 {
        s.push('…');
    }
    s.extend(&before[lead..]);
    s.push_str(&text[a..b]);
    s.extend(after.iter().take(SNIPPET_CONTEXT));
    if after.len() > SNIPPET_CONTEXT {
        s.push('…');
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Agrupa por transcrição; `rows` vem em ordem de tempo dentro de cada transcrição.
pub fn collect_hits<I: IntoIterator<Item = (String, i64, String)>>(rows: I, query: &str) -> HashMap<String, TextHit> {
    let q = fold(query.trim());
    let mut out: HashMap<String, TextHit> = HashMap::new();
    for (job, start_ms, text) in rows {
        let Some(&(a, b)) = find_folded(&text, &q, true).first() else { continue };
        out.entry(job)
            .and_modify(|h| h.count += 1)
            .or_insert_with(|| TextHit { count: 1, snippet: snippet(&text, a, b), start_ms });
    }
    out
}

/// Busca no texto de todas as transcrições concluídas. Abre a base só para leitura, então pode rodar em
/// paralelo com a interface e com um trabalho em andamento.
pub fn search_history(db: &Path, query: &str) -> anyhow::Result<HashMap<String, TextHit>> {
    use rusqlite::{Connection, OpenFlags};
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let mut st = conn.prepare(
        "SELECT s.job_id, s.start_ms, s.text FROM segment s JOIN job j ON j.id = s.job_id \
         WHERE j.state = 'DONE' ORDER BY s.job_id, s.start_ms, s.chunk_idx, s.seq",
    )?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
    Ok(collect_hits(rows.filter_map(Result::ok), query))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_case_and_accents() {
        assert_eq!(fold("Ação ÉRA Pão"), "acao era pao");
        assert!(contains("A Prefeitura de São Paulo", "sao paulo"));
        assert!(contains("acao", "AÇÃO"));
        assert!(!contains("abc", "   "));
    }

    #[test]
    fn ranges_point_to_original_text() {
        let t = "Reunião na reuniao e na REUNIÃO.";
        let r = find_all(t, "reunião");
        let found: Vec<&str> = r.iter().map(|&(a, b)| &t[a..b]).collect();
        assert_eq!(found, ["Reunião", "reuniao", "REUNIÃO"]);
        // texto já decomposto (NFD): o acento combinante fica dentro do intervalo
        let nfd: String = "café".nfd().collect();
        let r = find_all(&nfd, "cafe");
        assert_eq!(&nfd[r[0].0..r[0].1], "cafe");
        assert!(r[0].1 <= nfd.len());
    }

    #[test]
    fn groups_hits_by_job_with_snippet() {
        let long = format!("{} o contrato com a prefeitura foi assinado {}", "palavra ".repeat(10), "fim ".repeat(12));
        let rows = vec![
            ("a".to_string(), 1000, "Falamos do Contrato.".to_string()),
            ("a".to_string(), 5000, "Outro assunto.".to_string()),
            ("a".to_string(), 9000, "contrato de novo".to_string()),
            ("b".to_string(), 0, long),
            ("c".to_string(), 0, "nada".to_string()),
        ];
        let hits = collect_hits(rows, "contrato");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits["a"], TextHit { count: 2, snippet: "Falamos do Contrato.".into(), start_ms: 1000 });
        let s = &hits["b"].snippet;
        assert!(s.starts_with('…') && s.ends_with('…') && s.contains("o contrato com"), "{s}");
    }

    #[test]
    fn searches_the_journal_read_only() {
        let dir = std::env::temp_dir().join(format!("wd_search_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = dir.join("journal.db");
        let j = crate::pipeline::journal::Journal::open(&db).unwrap();
        let c = &j.conn;
        c.execute_batch(
            "INSERT INTO job (id, src_path, display_name, fingerprint, config_json, audio_stream, state, created_at, updated_at)
               VALUES ('done1','x','x','f','{}',0,'DONE',0,0), ('run1','y','y','g','{}',0,'TRANSCRIBING',0,0);
             INSERT INTO chunk (job_id, idx, start_sample, end_sample, pad_left, pad_right) VALUES ('done1',0,0,1,0,0), ('run1',0,0,1,0,0);
             INSERT INTO segment (job_id, chunk_idx, seq, start_ms, end_ms, text) VALUES
               ('done1',0,0,0,900,'Bom dia a todos'), ('done1',0,1,1000,1900,'O orçamento da obra'),
               ('run1',0,0,0,900,'orçamento parcial');",
        )
        .unwrap();
        let hits = search_history(&db, "orcamento").unwrap();
        assert_eq!(hits.keys().collect::<Vec<_>>(), ["done1"], "só transcrições concluídas");
        assert_eq!(hits["done1"].start_ms, 1000);
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
