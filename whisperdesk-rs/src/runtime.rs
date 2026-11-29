//! Preparação do runtime nativo: deve rodar antes de carregar o CTranslate2, tanto na UI quanto no worker.
//!
//! Bibliotecas CUDA (cuBLAS/cuDNN) vêm, em ordem: do pacote GPU baixado sob demanda (`gpu_pack`),
//! da pasta `cuda` ao lado do executável, ou do sistema.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Once;

use parking_lot::Mutex;

static PREPARED: Once = Once::new();
static ADDED: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![crate::gpu_pack::pack_dir()];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(base) = exe.parent() {
            dirs.push(base.join("cuda"));
            dirs.push(base.join("bin"));
        }
    }
    dirs.into_iter().filter(|d| d.is_dir()).collect()
}

/// (Re)registra as pastas de bibliotecas CUDA — chamado também logo após instalar o pacote GPU.
pub fn activate_cuda_dirs() {
    let mut g = ADDED.lock();
    let added = g.get_or_insert_with(HashSet::new);
    let new: Vec<PathBuf> = candidate_dirs().into_iter().filter(|d| !added.contains(d)).collect();
    if new.is_empty() {
        return;
    }
    for d in &new {
        added.insert(d.clone());
        #[cfg(windows)]
        unsafe {
            use std::os::windows::ffi::OsStrExt;
            let w: Vec<u16> = d.as_os_str().encode_wide().chain(Some(0)).collect();
            windows_sys::Win32::System::LibraryLoader::AddDllDirectory(w.as_ptr());
        }
    }
    // O CTranslate2 usa LoadLibrary sem LOAD_LIBRARY_SEARCH_USER_DIRS: o PATH também é necessário.
    let var = if cfg!(windows) { "PATH" } else { "LD_LIBRARY_PATH" };
    let mut parts: Vec<PathBuf> = new.clone();
    if let Some(cur) = std::env::var_os(var) {
        parts.extend(std::env::split_paths(&cur));
    }
    if let Ok(joined) = std::env::join_paths(parts) {
        std::env::set_var(var, joined);
    }
    #[cfg(target_os = "linux")]
    preload_linux(&new);
}

#[cfg(target_os = "linux")]
fn preload_linux(dirs: &[PathBuf]) {
    // O LD_LIBRARY_PATH não muda depois que o processo começa: carregar as .so com RTLD_GLOBAL faz o
    // dlopen do CTranslate2 encontrar as já carregadas.
    extern "C" {
        fn dlopen(filename: *const std::os::raw::c_char, flag: i32) -> *mut std::ffi::c_void;
    }
    const RTLD_NOW_GLOBAL: i32 = 0x2 | 0x100;
    let mut libs: Vec<PathBuf> = Vec::new();
    for d in dirs {
        if let Ok(rd) = std::fs::read_dir(d) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n.contains(".so") && (n.starts_with("libcublas") || n.starts_with("libcudnn")) {
                    libs.push(e.path());
                }
            }
        }
    }
    libs.sort();
    let mut pending = libs;
    while !pending.is_empty() {
        let mut left = Vec::new();
        for p in &pending {
            let c = std::ffi::CString::new(p.to_string_lossy().as_bytes()).unwrap();
            if unsafe { dlopen(c.as_ptr(), RTLD_NOW_GLOBAL) }.is_null() {
                left.push(p.clone());
            }
        }
        if left.len() == pending.len() {
            break;
        }
        pending = left;
    }
}

fn can_load(name: &str) -> bool {
    #[cfg(windows)]
    unsafe {
        let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let h = windows_sys::Win32::System::LibraryLoader::LoadLibraryW(w.as_ptr());
        return !h.is_null();
    }
    #[cfg(target_os = "linux")]
    unsafe {
        extern "C" {
            fn dlopen(filename: *const std::os::raw::c_char, flag: i32) -> *mut std::ffi::c_void;
        }
        let c = std::ffi::CString::new(name).unwrap();
        return !dlopen(c.as_ptr(), 0x2).is_null();
    }
    #[allow(unreachable_code)]
    {
        let _ = name;
        false
    }
}

/// As bibliotecas que o CTranslate2 carrega para CUDA estão resolvíveis neste processo?
pub fn cuda_libs_ready() -> bool {
    prepare();
    let req = crate::gpu_pack::required();
    !req.is_empty() && req.iter().all(|n| can_load(n))
}

pub fn prepare() {
    PREPARED.call_once(|| {
        if std::env::var_os("CT2_CUDA_CACHING_ALLOCATOR_CONFIG").is_none() {
            std::env::set_var("CT2_CUDA_CACHING_ALLOCATOR_CONFIG", "4,3,12,419430400");
        }
        if std::env::var_os("KMP_DUPLICATE_LIB_OK").is_none() {
            std::env::set_var("KMP_DUPLICATE_LIB_OK", "TRUE");
        }
        activate_cuda_dirs();
    });
}
