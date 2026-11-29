//! Instância única (equivalente ao QLocalServer do app original).
//!
//! A segunda execução envia o caminho do arquivo (ou vazio) para a primeira e sai. O nome do
//! canal é o mesmo do app Python (`WhisperDesk-<sha1(usuário)[:12]>`, pipe nomeado no Windows),
//! então as duas versões também se reconhecem.

use std::io::{Read, Write};

use crossbeam_channel::{unbounded, Receiver};
use once_cell::sync::OnceCell;
use interprocess::local_socket::{prelude::*, GenericNamespaced, ListenerOptions, Stream};
use sha1::{Digest, Sha1};

fn user_name() -> String {
    // mesma ordem do getpass.getuser()
    for k in ["LOGNAME", "USER", "LNAME", "USERNAME"] {
        if let Ok(v) = std::env::var(k) {
            if !v.is_empty() {
                return v;
            }
        }
    }
    "user".into()
}

pub fn server_name() -> String {
    let h = hex::encode(Sha1::digest(user_name().as_bytes()));
    format!("WhisperDesk-{}", &h[..12])
}

/// Tenta entregar `path` a uma instância já aberta. `true` = entregue (esta deve sair).
pub fn forward(path: &str) -> bool {
    let Ok(name) = server_name().to_ns_name::<GenericNamespaced>() else { return false };
    let Ok(mut s) = Stream::connect(name) else { return false };
    let ok = s.write_all(path.as_bytes()).is_ok();
    let _ = s.flush();
    ok
}

/// Passa a escutar; cada mensagem recebida (caminho, possivelmente vazio) sai no canal.
pub fn listen() -> Option<Receiver<String>> {
    let name = server_name().to_ns_name::<GenericNamespaced>().ok()?;
    let listener = match ListenerOptions::new().name(name).create_sync() {
        Ok(l) => l,
        Err(e) => {
            log::warn!("instância única indisponível: {e}");
            return None;
        }
    };
    let (tx, rx) = unbounded();
    std::thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut c) = conn else { continue };
                let mut buf = Vec::new();
                let _ = c.read_to_end(&mut buf);
                let s = String::from_utf8_lossy(&buf).trim().to_string();
                if tx.send(s).is_err() {
                    break;
                }
            }
        })
        .ok()?;
    Some(rx)
}

/// Canal de arquivos vindos de outras instâncias (preenchido em `main`).
pub static EXTERNAL: OnceCell<Receiver<String>> = OnceCell::new();
/// Arquivo passado na linha de comando desta instância.
pub static INITIAL_FILE: OnceCell<String> = OnceCell::new();
