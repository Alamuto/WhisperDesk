//! Exportação como documento de leitura: Markdown (.md) e Word (.docx).
//!
//! A transcrição vira parágrafos: um novo começa quando muda o falante, numa pausa longa ou quando o
//! parágrafo já está comprido e a frase terminou. Cada parágrafo leva o tempo de início e o falante.
//! O cabeçalho usa só dados (nome do arquivo, duração, modelo, idioma), sem texto a traduzir.

use std::io::Write;

use serde_json::{Map, Value};

use super::exporters::fmt_short;
use super::segmenter::{ends_with_any, SENTENCE_END};
use super::types::Segment;

/// Pausa que abre um parágrafo novo.
const PARA_GAP_MS: i64 = 2500;
/// A partir deste tamanho, o parágrafo fecha no próximo fim de frase.
const PARA_SOFT_CHARS: usize = 600;

#[derive(Debug, Clone, PartialEq)]
pub struct Paragraph {
    pub start_ms: i64,
    pub speaker: Option<String>,
    pub text: String,
}

/// Agrupa os segmentos (em ordem temporal) em parágrafos.
pub fn paragraphs(segments: &[Segment]) -> Vec<Paragraph> {
    let mut out: Vec<Paragraph> = Vec::new();
    let mut last_end: Option<i64> = None;
    for s in segments {
        let text = s.text.trim();
        if text.is_empty() {
            continue;
        }
        let speaker = s.speaker.clone().filter(|x| !x.is_empty());
        let new_para = match (out.last(), last_end) {
            (Some(p), Some(end)) => {
                p.speaker != speaker
                    || s.start_ms - end >= PARA_GAP_MS
                    || (p.text.chars().count() >= PARA_SOFT_CHARS && ends_with_any(&p.text, SENTENCE_END))
            }
            _ => true,
        };
        if new_para {
            out.push(Paragraph { start_ms: s.start_ms, speaker, text: text.to_string() });
        } else if let Some(p) = out.last_mut() {
            p.text.push(' ');
            p.text.push_str(text);
        }
        last_end = Some(s.end_ms);
    }
    out
}

/// Título (nome do arquivo sem extensão) e linha de detalhes ("12:34 · large-v3-turbo · pt").
fn header(metadata: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let title = metadata
        .get("source")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| {
            // o histórico pode trazer caminhos do Windows mesmo lido em outro sistema: os dois separadores valem
            let name = s.rsplit(['/', '\\']).next().unwrap_or(s);
            std::path::Path::new(name).file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| name.to_string())
        });
    let mut parts: Vec<String> = Vec::new();
    if let Some(d) = metadata.get("duration_s").and_then(|v| v.as_f64()).filter(|d| *d > 0.0) {
        parts.push(fmt_short((d * 1000.0).round() as i64));
    }
    for k in ["model", "language"] {
        if let Some(v) = metadata.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            parts.push(v.to_string());
        }
    }
    (title, (!parts.is_empty()).then(|| parts.join(" · ")))
}

// ------------------------------------------------------------------ Markdown

/// Escapa o que o Markdown interpretaria como formatação dentro de um parágrafo.
fn md_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' | '~') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub fn to_markdown(segments: &[Segment], metadata: &Map<String, Value>) -> String {
    let mut out = String::new();
    let (title, details) = header(metadata);
    if let Some(t) = title {
        out.push_str(&format!("# {}\n\n", md_escape(&t)));
    }
    if let Some(d) = details {
        out.push_str(&format!("*{}*\n\n", md_escape(&d)));
    }
    for p in paragraphs(segments) {
        out.push_str(&format!("**[{}]**", fmt_short(p.start_ms)));
        if let Some(sp) = &p.speaker {
            out.push_str(&format!(" **{}:**", md_escape(sp)));
        }
        out.push(' ');
        out.push_str(&md_escape(&p.text));
        out.push_str("\n\n");
    }
    out
}

// ------------------------------------------------------------------ DOCX

/// Escapa para texto XML e descarta os caracteres de controle que o XML 1.0 não aceita.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(' '),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

fn run(text: &str, props: &str) -> String {
    format!("<w:r>{props}<w:t xml:space=\"preserve\">{}</w:t></w:r>", xml_escape(text))
}

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>"#;

const ROOT_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;

const DOC_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

const STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Calibri" w:cs="Calibri"/><w:sz w:val="22"/><w:szCs w:val="22"/><w:lang w:val="pt-BR"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after="160" w:line="276" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:qFormat/></w:style><w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:qFormat/><w:pPr><w:spacing w:after="80"/></w:pPr><w:rPr><w:sz w:val="40"/><w:szCs w:val="40"/></w:rPr></w:style><w:style w:type="paragraph" w:styleId="Subtitle"><w:name w:val="Subtitle"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:qFormat/><w:pPr><w:spacing w:after="320"/></w:pPr><w:rPr><w:color w:val="666666"/></w:rPr></w:style></w:styles>"#;

/// `word/document.xml`.
pub fn docx_document_xml(segments: &[Segment], metadata: &Map<String, Value>) -> String {
    let mut body = String::new();
    let (title, details) = header(metadata);
    if let Some(t) = title {
        body.push_str(&format!("<w:p><w:pPr><w:pStyle w:val=\"Title\"/></w:pPr>{}</w:p>", run(&t, "")));
    }
    if let Some(d) = details {
        body.push_str(&format!("<w:p><w:pPr><w:pStyle w:val=\"Subtitle\"/></w:pPr>{}</w:p>", run(&d, "")));
    }
    for p in paragraphs(segments) {
        body.push_str("<w:p>");
        body.push_str(&run(&format!("[{}] ", fmt_short(p.start_ms)), "<w:rPr><w:color w:val=\"808080\"/></w:rPr>"));
        if let Some(sp) = &p.speaker {
            body.push_str(&run(&format!("{sp}: "), "<w:rPr><w:b/><w:bCs/></w:rPr>"));
        }
        body.push_str(&run(&p.text, ""));
        body.push_str("</w:p>");
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1418\" w:right=\"1418\" w:bottom=\"1418\" w:left=\"1418\" w:header=\"709\" w:footer=\"709\" w:gutter=\"0\"/></w:sectPr></w:body></w:document>"
    )
}

/// Grava o pacote .docx (zip com as quatro partes mínimas do WordprocessingML).
pub fn write_docx<W: Write + std::io::Seek>(w: W, segments: &[Segment], metadata: &Map<String, Value>) -> anyhow::Result<()> {
    let mut z = zip::ZipWriter::new(w);
    let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in [
        ("[Content_Types].xml", CONTENT_TYPES.to_string()),
        ("_rels/.rels", ROOT_RELS.to_string()),
        ("word/_rels/document.xml.rels", DOC_RELS.to_string()),
        ("word/styles.xml", STYLES.to_string()),
        ("word/document.xml", docx_document_xml(segments, metadata)),
    ] {
        z.start_file(name, opt)?;
        z.write_all(data.as_bytes())?;
    }
    z.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn seg(start: i64, end: i64, text: &str, speaker: Option<&str>) -> Segment {
        let mut s = Segment::default();
        s.start_ms = start;
        s.end_ms = end;
        s.text = text.to_string();
        s.speaker = speaker.map(String::from);
        s
    }

    #[test]
    fn groups_by_speaker_and_pause() {
        let segs = vec![
            seg(0, 1000, " Olá.", Some("A")),
            seg(1100, 2000, " Tudo bem?", Some("A")),
            seg(2100, 3000, " Sim.", Some("B")),
            seg(9000, 9500, " Depois.", Some("B")),
            seg(9600, 9700, "  ", Some("B")),
        ];
        let p = paragraphs(&segs);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0], Paragraph { start_ms: 0, speaker: Some("A".into()), text: "Olá. Tudo bem?".into() });
        assert_eq!(p[1].text, "Sim.");
        assert_eq!((p[2].start_ms, p[2].text.as_str()), (9000, "Depois."));
    }

    #[test]
    fn long_paragraph_breaks_at_sentence_end() {
        let long = "palavra ".repeat(80).trim().to_string() + ".";
        let segs = vec![seg(0, 1000, &long, None), seg(1000, 2000, "Outra frase.", None)];
        assert_eq!(paragraphs(&segs).len(), 2);
        let no_end = "palavra ".repeat(80);
        let segs = vec![seg(0, 1000, &no_end, None), seg(1000, 2000, "continua.", None)];
        assert_eq!(paragraphs(&segs).len(), 1);
    }

    #[test]
    fn markdown_escapes_and_headers() {
        let meta = json!({"source": "C:\\x\\Reunião *final*.mp3", "duration_s": 754.2, "model": "large-v3-turbo", "language": "pt"});
        let md = to_markdown(&[seg(65_000, 66_000, " use *negrito* e [link]", Some("Falante 1"))], meta.as_object().unwrap());
        assert!(md.starts_with("# Reunião \\*final\\*\n\n*12:34 · large-v3-turbo · pt*\n\n"), "{md}");
        assert!(md.contains("**[01:05]** **Falante 1:** use \\*negrito\\* e \\[link\\]\n"), "{md}");
        assert_eq!(to_markdown(&[], &Map::new()), "");
    }

    /// Exporta a transcrição mais recente do histórico como .md e .docx em `EXP_DIR` (ignorado; rodar à mão
    /// com `WHISPERDESK_HOME` apontando para uma pasta de dados de teste).
    #[test]
    #[ignore]
    fn export_latest_job() {
        let dir = std::path::PathBuf::from(std::env::var("EXP_DIR").expect("EXP_DIR"));
        let row = super::super::service::history(1).into_iter().next().expect("histórico vazio");
        for fmt in ["md", "docx"] {
            let p = dir.join(format!("export.{fmt}"));
            super::super::service::export(&row.id, fmt, &p, None, Default::default()).unwrap();
            println!("EXPORTED {} {} bytes", p.display(), std::fs::metadata(&p).unwrap().len());
        }
    }

    #[test]
    fn docx_is_valid_zip_with_escaped_xml() {
        let meta = json!({"source": "a&b.wav"});
        let segs = [seg(0, 1000, " 1 < 2 & \u{1}\"x\"", Some("A"))];
        let mut buf = std::io::Cursor::new(Vec::new());
        write_docx(&mut buf, &segs, meta.as_object().unwrap()).unwrap();
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(buf.into_inner())).unwrap();
        let names: Vec<String> = (0..z.len()).map(|i| z.by_index(i).unwrap().name().to_string()).collect();
        for n in ["[Content_Types].xml", "_rels/.rels", "word/_rels/document.xml.rels", "word/styles.xml", "word/document.xml"] {
            assert!(names.iter().any(|x| x == n), "{n} ausente");
        }
        let mut doc = String::new();
        std::io::Read::read_to_string(&mut z.by_name("word/document.xml").unwrap(), &mut doc).unwrap();
        assert!(doc.contains(">a&amp;b</w:t>"));
        assert!(doc.contains(">1 &lt; 2 &amp; &quot;x&quot;</w:t>"));
        assert!(!doc.contains('\u{1}'));
    }
}
