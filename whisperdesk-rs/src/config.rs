//! Configuração persistente (JSON em %APPDATA%\WhisperDesk\config.json), com escrita atômica.

use std::io::Write;

use once_cell::sync::Lazy;
use parking_lot::ReentrantMutex;
use serde_json::{json, Map, Value};
use std::cell::RefCell;

use crate::paths;

pub type Config = Map<String, Value>;

pub fn defaults() -> Config {
    let v = json!({
        "model_size": "large-v3-turbo",
        "language": null,
        "task": "transcribe",
        "device": "cuda",
        "compute_type": "float16",
        "vad_filter": true,
        "beam_size": 5,
        "temperature": 0.0,
        "theme": "dark",
        "ui_language": null,
        "window_width": 1280,
        "window_height": 800,
    });
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

struct State {
    cache: Option<Config>,
    migrated: bool,
    /// não havia configuração salva quando o app abriu (nem desta versão, nem da Python)
    fresh: bool,
}

static LOCK: Lazy<ReentrantMutex<RefCell<State>>> =
    Lazy::new(|| ReentrantMutex::new(RefCell::new(State { cache: None, migrated: false, fresh: false })));

fn path() -> std::path::PathBuf {
    let g = LOCK.lock();
    let mut st = g.borrow_mut();
    if !st.migrated {
        st.migrated = true;
        paths::migrate_legacy();
        st.fresh = !paths::config_path().is_file();
    }
    paths::config_path()
}

/// Primeira execução neste computador: não havia `config.json` antes deste processo gravar um.
pub fn is_fresh() -> bool {
    path();
    LOCK.lock().borrow().fresh
}

fn write(data: &Config) {
    let p = path();
    let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let tmp = dir.join(format!(".config.{}.tmp", uuid::Uuid::new_v4().simple()));
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        let text = serde_json::to_string_pretty(&Value::Object(data.clone())).unwrap_or_default();
        f.write_all(text.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &p)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn merged(saved: Config) -> Config {
    let mut out = defaults();
    for (k, v) in saved {
        out.insert(k, v);
    }
    out
}

pub fn load() -> Config {
    let g = LOCK.lock();
    if let Some(c) = &g.borrow().cache {
        return c.clone();
    }
    let p = path();
    let mut saved = Config::new();
    if p.is_file() {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text) {
                saved = m;
            }
        }
    }
    let c = merged(saved);
    g.borrow_mut().cache = Some(c.clone());
    c
}

pub fn save(config: &Config) {
    let g = LOCK.lock();
    let m = merged(config.clone());
    write(&m);
    g.borrow_mut().cache = Some(m);
}

pub fn get(key: &str) -> Value {
    load().get(key).cloned().unwrap_or(Value::Null)
}

pub fn get_str(key: &str) -> Option<String> {
    match get(key) {
        Value::String(s) => Some(s),
        _ => None,
    }
}

pub fn get_bool(key: &str, default: bool) -> bool {
    match get(key) {
        Value::Bool(b) => b,
        Value::Number(n) => n.as_i64().map(|v| v != 0).unwrap_or(default),
        _ => default,
    }
}

pub fn get_i64(key: &str, default: i64) -> i64 {
    match get(key) {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(default),
        _ => default,
    }
}

pub fn set_value(key: &str, value: Value) {
    let g = LOCK.lock();
    let mut c = load();
    c.insert(key.to_string(), value);
    save(&c);
    drop(g);
}

pub fn reset() -> Config {
    let g = LOCK.lock();
    let d = defaults();
    write(&d);
    g.borrow_mut().cache = Some(d.clone());
    d
}
