//! `whisperdesk-cli`: a linha de comando do WhisperDesk num terminal.
//!
//! O `WhisperDesk.exe` é um programa de janela: chamado de um terminal, o prompt volta na hora e a saída se
//! perde. Este lançador de console roda `WhisperDesk.exe --transcribe <argumentos>` ao lado dele, com o
//! stdout e o stderr no terminal, espera terminar e devolve o mesmo código de saída. O Ctrl+C vira um pedido
//! de pausa (o job fica retomável); um segundo Ctrl+C encerra na hora.

use std::io::Write;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Quantos Ctrl+C chegaram.
static CTRL_C: AtomicU32 = AtomicU32::new(0);

#[cfg(windows)]
unsafe extern "system" fn on_ctrl(_kind: u32) -> i32 {
    CTRL_C.fetch_add(1, Ordering::SeqCst);
    1
}

fn install_ctrl_handler() {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl), 1);
    }
}

fn main() -> ExitCode {
    let exe_name = if cfg!(windows) { "WhisperDesk.exe" } else { "WhisperDesk" };
    let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(exe_name))).filter(|p| p.is_file()) else {
        eprintln!("{exe_name} not found next to whisperdesk-cli.");
        return ExitCode::from(1);
    };
    install_ctrl_handler();
    let mut child = match Command::new(&exe)
        .arg("--transcribe")
        .args(std::env::args_os().skip(1))
        .env("WHISPERDESK_CLI_LAUNCHER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}: {e}", exe.display());
            return ExitCode::from(1);
        }
    };
    let mut stdin = child.stdin.take();
    let mut sent = 0;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8),
            Ok(None) => {}
            Err(_) => return ExitCode::from(1),
        }
        let n = CTRL_C.load(Ordering::SeqCst);
        if n > sent {
            sent = n;
            if n == 1 {
                if let Some(s) = stdin.as_mut() {
                    let _ = s.write_all(b"cancel\n");
                    let _ = s.flush();
                }
            } else {
                let _ = child.kill();
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
