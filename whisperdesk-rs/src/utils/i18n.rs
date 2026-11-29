//! Traduções da interface (10 idiomas). As tabelas vêm de `assets/i18n.json`, exportadas do app original.
//! O árabe é convertido para formas de apresentação (ver `arabic.rs`) por causa do gpui.

use std::collections::HashMap;

use once_cell::sync::Lazy;
use parking_lot::RwLock;
use serde_json::Value;

struct Tables {
    languages: Vec<(String, String)>,
    strings: HashMap<String, HashMap<String, String>>,
}

static TABLES: Lazy<Tables> = Lazy::new(|| {
    let v: Value = serde_json::from_str(include_str!("../../assets/i18n.json")).expect("i18n.json");
    let languages = v["languages"]
        .as_object()
        .map(|o| o.iter().map(|(k, v)| (k.clone(), super::arabic::shape(v.as_str().unwrap_or_default()))).collect())
        .unwrap_or_default();
    let strings = v["strings"]
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(lang, t)| {
                    let m = t
                        .as_object()
                        .map(|t| t.iter().map(|(k, v)| (k.clone(), super::arabic::join_forms(v.as_str().unwrap_or_default()))).collect())
                        .unwrap_or_default();
                    (lang.clone(), m)
                })
                .collect()
        })
        .unwrap_or_default();
    Tables { languages, strings }
});

static CURRENT: RwLock<String> = RwLock::new(String::new());

/// (código, nome nativo), na ordem do app original.
pub fn ui_languages() -> &'static [(String, String)] {
    &TABLES.languages
}

fn is_supported(code: &str) -> bool {
    TABLES.languages.iter().any(|(c, _)| c == code)
}

pub fn get_ui_language() -> String {
    let c = CURRENT.read();
    if c.is_empty() {
        "en".into()
    } else {
        c.clone()
    }
}

/// Define o idioma da interface e persiste na configuração.
pub fn set_ui_language(code: &str) {
    if is_supported(code) {
        *CURRENT.write() = code.to_string();
        crate::config::set_value("ui_language", Value::String(code.to_string()));
    }
}

fn system_language() -> String {
    let raw = sys_locale().unwrap_or_else(|| "en".into());
    let code = raw.split(['_', '-']).next().unwrap_or("en").to_lowercase();
    if is_supported(&code) {
        code
    } else {
        "en".into()
    }
}

fn sys_locale() -> Option<String> {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetUserDefaultLocaleName(lp: *mut u16, cch: i32) -> i32;
        }
        let mut buf = [0u16; 85];
        let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        if n > 1 {
            return Some(String::from_utf16_lossy(&buf[..(n - 1) as usize]));
        }
        None
    }
    #[cfg(not(windows))]
    {
        std::env::var("LC_ALL").ok().or_else(|| std::env::var("LC_MESSAGES").ok()).or_else(|| std::env::var("LANG").ok())
    }
}

/// Idioma salvo, ou o do sistema na primeira execução. Chamar uma vez na inicialização.
pub fn init_i18n() {
    let saved = crate::config::get_str("ui_language").unwrap_or_default();
    *CURRENT.write() = if is_supported(&saved) { saved } else { system_language() };
}

/// Traduz uma chave; cai para o inglês quando ausente no idioma atual.
pub fn tr(key: &str) -> String {
    super::arabic::visual(&raw(key))
}

/// Texto da tabela em ordem lógica (formas ligadas, sem reordenação bidi).
fn raw(key: &str) -> String {
    let lang = get_ui_language();
    TABLES
        .strings
        .get(&lang)
        .and_then(|m| m.get(key))
        .or_else(|| TABLES.strings.get("en").and_then(|m| m.get(key)))
        .cloned()
        .unwrap_or_else(|| key.to_string())
}

/// Traduz com substituição de `{placeholder}` (equivalente a `str.format(**kwargs)`).
pub fn trf(key: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut s = raw(key);
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), &v.to_string());
    }
    // reordena só depois de substituir: as chaves `{x}` não podem passar pelo bidi
    super::arabic::visual(&s)
}

#[macro_export]
macro_rules! tr {
    ($key:expr) => { $crate::utils::i18n::tr($key) };
    ($key:expr, $($name:ident = $val:expr),+ $(,)?) => {
        $crate::utils::i18n::trf($key, &[$((stringify!($name), &$val as &dyn std::fmt::Display)),+])
    };
}

pub fn is_rtl() -> bool {
    get_ui_language() == "ar"
}
