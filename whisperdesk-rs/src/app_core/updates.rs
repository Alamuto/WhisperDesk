//! Aviso de nova versão: consulta o último release do GitHub (no máximo uma vez por dia, desligável no
//! menu). Só lê o número da versão e o link da página; nada é baixado nem enviado além da requisição.

use std::time::Duration;

use crossbeam_channel::Receiver;
use serde_json::Value;

pub const RELEASES_API: &str = "https://api.github.com/repos/Alamuto/whisperdesk-rs/releases/latest";
pub const RELEASES_PAGE: &str = "https://github.com/Alamuto/whisperdesk-rs/releases/latest";

/// Intervalo mínimo entre verificações automáticas.
pub const AUTO_INTERVAL_S: f64 = 24.0 * 3600.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub url: String,
}

/// "v2.10.0" → [2, 10, 0]; sufixos como "-beta" fazem a versão não ser oferecida.
pub fn parse_version(s: &str) -> Option<Vec<u64>> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() {
        return None;
    }
    s.split('.').map(|p| p.parse::<u64>().ok()).collect()
}

/// `true` se `remote` for estritamente mais nova que `local`.
pub fn is_newer(remote: &str, local: &str) -> bool {
    match (parse_version(remote), parse_version(local)) {
        (Some(mut r), Some(mut l)) => {
            let n = r.len().max(l.len());
            r.resize(n, 0);
            l.resize(n, 0);
            r > l
        }
        _ => false,
    }
}

/// Versão em execução (`WD_DEBUG_VERSION` finge outra, para testar o aviso).
pub fn current_version() -> String {
    std::env::var("WD_DEBUG_VERSION").ok().filter(|v| parse_version(v).is_some()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

/// Interpreta a resposta da API de releases; `None` para rascunhos, pré-releases e tags inválidas.
pub fn parse_release(v: &Value) -> Option<Release> {
    if v.get("draft").and_then(Value::as_bool).unwrap_or(false) || v.get("prerelease").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let tag = v.get("tag_name")?.as_str()?;
    parse_version(tag)?;
    let url = v
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://github.com/"))
        .unwrap_or(RELEASES_PAGE);
    Some(Release { version: tag.trim_start_matches(['v', 'V']).to_string(), url: url.to_string() })
}

/// Consulta o último release. `Ok(Some)` só quando ele é mais novo que a versão em execução.
pub fn check() -> Result<Option<Release>, String> {
    let ag = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .user_agent(&format!("WhisperDesk/{}", current_version()))
        .build();
    let resp = ag
        .get(RELEASES_API)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("HTTP {code}"),
            ureq::Error::Transport(t) => t.to_string(),
        })?;
    let v: Value = resp.into_json().map_err(|e| e.to_string())?;
    let rel = parse_release(&v).ok_or_else(|| "resposta sem versão válida".to_string())?;
    Ok(is_newer(&rel.version, &current_version()).then_some(rel))
}

/// Verificação em segundo plano, lida pela interface a cada quadro.
#[derive(Default)]
pub struct UpdateTask {
    rx: Option<Receiver<Result<Option<Release>, String>>>,
    /// Pedida pelo usuário no menu (mostra também "já está atualizado" e erros).
    pub manual: bool,
}

impl UpdateTask {
    pub fn is_running(&self) -> bool {
        self.rx.is_some()
    }

    pub fn start(&mut self, manual: bool) {
        if self.is_running() {
            self.manual |= manual;
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        std::thread::spawn(move || {
            let r = check();
            match &r {
                Ok(Some(rel)) => log::info!("Atualização: versão {} disponível", rel.version),
                Ok(None) => log::info!("Atualização: {} é a versão mais recente", current_version()),
                Err(e) => log::warn!("Atualização: falha na verificação: {e}"),
            }
            let _ = tx.send(r);
        });
        self.rx = Some(rx);
        self.manual = manual;
    }

    /// Resultado, quando a verificação terminou: `(manual, resultado)`.
    pub fn pump(&mut self) -> Option<(bool, Result<Option<Release>, String>)> {
        let r = self.rx.as_ref()?.try_recv().ok()?;
        self.rx = None;
        Some((std::mem::take(&mut self.manual), r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v2.2.4", "2.2.3"));
        assert!(is_newer("2.10.0", "2.9.9"));
        assert!(is_newer("3", "2.9"));
        assert!(!is_newer("v2.2.3", "2.2.3"));
        assert!(!is_newer("2.2.3.0", "2.2.3"));
        assert!(!is_newer("2.2.2", "2.2.3"));
        assert!(!is_newer("2.3.0-beta", "2.2.3"));
        assert!(!is_newer("lixo", "2.2.3"));
    }

    #[test]
    fn parses_release() {
        let v = json!({"tag_name": "v2.3.0", "html_url": "https://github.com/Alamuto/whisperdesk-rs/releases/tag/v2.3.0", "draft": false, "prerelease": false});
        assert_eq!(
            parse_release(&v),
            Some(Release { version: "2.3.0".into(), url: "https://github.com/Alamuto/whisperdesk-rs/releases/tag/v2.3.0".into() })
        );
        assert_eq!(parse_release(&json!({"tag_name": "v2.3.0", "prerelease": true})), None);
        let odd = parse_release(&json!({"tag_name": "2.3.0", "html_url": "https://evil.example/x"})).unwrap();
        assert_eq!(odd.url, RELEASES_PAGE);
    }
}
