//! Pacote de aceleração por GPU (bibliotecas NVIDIA cuBLAS/cuDNN), baixado sob demanda.
//!
//! As bibliotecas vêm das wheels oficiais da NVIDIA no PyPI, com versão e SHA-256 fixados aqui;
//! apenas os arquivos necessários são extraídos para a pasta local do app. Retomável e cancelável.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, bail, Result};
use sha2::{Digest, Sha256};

pub const PACK_ID: &str = "cu12-1";

pub struct Wheel {
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    pub members: &'static [&'static str],
    pub names: &'static [&'static str],
}

const WIN: &[Wheel] = &[Wheel {
    url: "https://files.pythonhosted.org/packages/20/e2/fc9a0e985249d873150276d5afb02e39a66817fedbf1a385724393e505ed/nvidia_cublas_cu12-12.9.2.10-py3-none-win_amd64.whl",
    sha256: "623f43027d40d44ceadf0043f002bd25cf353e8f13ce90b9a87057019f560661",
    size: 553_162_896,
    members: &["nvidia/cublas/bin/"],
    names: &["cublas64_12.dll", "cublasLt64_12.dll"],
}];

const LINUX: &[Wheel] = &[
    Wheel {
        url: "https://files.pythonhosted.org/packages/cb/c0/0a517bfe63ccd3b92eb254d264e28fca3c7cab75d07daea315250fb1bf73/nvidia_cublas_cu12-12.9.2.10-py3-none-manylinux_2_27_x86_64.whl",
        sha256: "e4f53a8ca8c5d6e8c492d0d0a3d565ecb59a751b19cfdaa4f6da0ab2104c1702",
        size: 581_240_110,
        members: &["nvidia/cublas/lib/"],
        names: &["libcublas.so", "libcublasLt.so"],
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/2a/16/be895437624ae0400bda2b4bb69336cdb43346545e54edb15389d193a3b3/nvidia_cudnn_cu12-9.28.1.4-py3-none-manylinux_2_27_x86_64.whl",
        sha256: "cbcf6f33c77fef3aa61d3fec36f2e89b07eb27d65b9f369c1adf3cfee08c2c21",
        size: 716_579_350,
        members: &["nvidia/cudnn/lib/"],
        names: &["libcudnn"],
    },
];

pub fn platform_key() -> Option<&'static str> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some("win")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux")
    } else {
        None
    }
}

fn wheels() -> &'static [Wheel] {
    match platform_key() {
        Some("win") => WIN,
        Some("linux") => LINUX,
        _ => &[],
    }
}

pub fn required() -> &'static [&'static str] {
    match platform_key() {
        Some("win") => &["cublas64_12.dll", "cublasLt64_12.dll"],
        Some("linux") => &["libcublas.so.12", "libcublasLt.so.12", "libcudnn.so.9"],
        _ => &[],
    }
}

pub fn pack_dir() -> PathBuf {
    crate::paths::local_dir().join("gpu").join(PACK_ID)
}

fn marker() -> PathBuf {
    pack_dir().join("pack.json")
}

pub fn is_installed() -> bool {
    if platform_key().is_none() {
        return false;
    }
    let Ok(txt) = fs::read_to_string(marker()) else { return false };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) else { return false };
    let files: Vec<String> =
        v.get("files").and_then(|f| f.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    !files.is_empty() && files.iter().all(|f| pack_dir().join(f).is_file())
}

pub fn download_size_mb() -> u64 {
    wheels().iter().map(|w| w.size).sum::<u64>() >> 20
}

#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}
impl std::error::Error for Cancelled {}

fn download(w: &Wheel, dst: &Path, on_bytes: &mut dyn FnMut(u64), cancel: Option<&AtomicBool>) -> Result<()> {
    let is_cancel = || cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false);
    let mut have = fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
    if have > w.size {
        fs::remove_file(dst)?;
        have = 0;
    }
    if have < w.size {
        let mut req = ureq::get(w.url).set("User-Agent", "WhisperDesk-gpu-pack").timeout(std::time::Duration::from_secs(60));
        if have > 0 {
            req = req.set("Range", &format!("bytes={have}-"));
        }
        let resp = req.call()?;
        if have > 0 && resp.status() != 206 {
            have = 0;
        }
        on_bytes(have);
        let mut f = if have > 0 { fs::OpenOptions::new().append(true).open(dst)? } else { fs::File::create(dst)? };
        let mut r = resp.into_reader();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if is_cancel() {
                return Err(Cancelled.into());
            }
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n])?;
            have += n as u64;
            on_bytes(have);
        }
    }
    let mut h = Sha256::new();
    let mut f = fs::File::open(dst)?;
    let mut buf = vec![0u8; 1 << 22];
    loop {
        if is_cancel() {
            return Err(Cancelled.into());
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    if hex::encode(h.finalize()) != w.sha256 {
        let _ = fs::remove_file(dst);
        bail!("checksum");
    }
    Ok(())
}

fn extract(w: &Wheel, wheel: &Path, out: &Path) -> Result<Vec<String>> {
    let mut z = zip::ZipArchive::new(fs::File::open(wheel)?)?;
    let mut got = Vec::new();
    for i in 0..z.len() {
        let mut e = z.by_index(i)?;
        let name = e.name().to_string();
        if e.is_dir() || !w.members.iter().any(|m| name.starts_with(m)) {
            continue;
        }
        let base = name.rsplit('/').next().unwrap_or("").to_string();
        if !w.names.is_empty() && !w.names.iter().any(|n| base.starts_with(n)) {
            continue;
        }
        if base.is_empty() || base == "." || base == ".." {
            continue;
        }
        let mut dst = fs::File::create(out.join(&base))?;
        std::io::copy(&mut e, &mut dst)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(out.join(&base), fs::Permissions::from_mode(0o755));
        }
        got.push(base);
    }
    Ok(got)
}

fn free_space(p: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let w: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0u64;
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        if ok != 0 {
            return Some(free);
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        None
    }
}

/// Baixa, verifica e extrai o pacote. `on_progress(bytes_baixados, bytes_totais)`.
pub fn install(mut on_progress: impl FnMut(u64, u64), cancel: Option<&AtomicBool>) -> Result<PathBuf> {
    if platform_key().is_none() {
        bail!("unsupported platform");
    }
    let ws = wheels();
    let total: u64 = ws.iter().map(|w| w.size).sum();
    let out = pack_dir();
    fs::create_dir_all(&out)?;
    let dl = out.join(".download");
    fs::create_dir_all(&dl)?;
    let need = total * 2 + (256 << 20);
    if let Some(free) = free_space(&out) {
        if free < need {
            bail!("disk: {} MB / {} MB", need >> 20, free >> 20);
        }
    }
    let mut done_before = 0u64;
    let mut files = Vec::new();
    for w in ws {
        let part = dl.join(w.url.rsplit('/').next().unwrap());
        download(w, &part, &mut |n| on_progress(done_before + n, total), cancel)?;
        files.extend(extract(w, &part, &out)?);
        let _ = fs::remove_file(&part);
        done_before += w.size;
    }
    let missing: Vec<&&str> = required().iter().filter(|f| !files.iter().any(|g| g == **f)).collect();
    if !missing.is_empty() {
        return Err(anyhow!("missing {missing:?}"));
    }
    let _ = fs::remove_dir_all(&dl);
    files.sort();
    files.dedup();
    fs::write(marker(), serde_json::json!({"id": PACK_ID, "files": files}).to_string())?;
    on_progress(total, total);
    Ok(out)
}

pub fn remove() {
    let _ = fs::remove_dir_all(pack_dir());
}
