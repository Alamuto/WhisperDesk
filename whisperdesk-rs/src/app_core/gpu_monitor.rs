//! Monitoramento de GPU: NVML para disponibilidade, VRAM e nome.

use once_cell::sync::OnceCell;
use parking_lot::Mutex;

#[derive(Clone, Debug)]
pub struct GpuInfo {
    pub used_mb: f64,
    pub total_mb: f64,
    pub name: String,
}

impl GpuInfo {
    pub fn free_mb(&self) -> f64 {
        (self.total_mb - self.used_mb).max(0.0)
    }
    pub fn used_gb(&self) -> f64 {
        self.used_mb / 1024.0
    }
    pub fn total_gb(&self) -> f64 {
        self.total_mb / 1024.0
    }
    pub fn usage_pct(&self) -> f64 {
        if self.total_mb > 0.0 {
            self.used_mb / self.total_mb * 100.0
        } else {
            0.0
        }
    }
    pub fn display_str(&self) -> String {
        format!("{:.1}/{:.1} GB", self.used_gb(), self.total_gb())
    }
}

static NVML: OnceCell<Option<nvml_wrapper::Nvml>> = OnceCell::new();
static CUDA_OK: Mutex<Option<bool>> = Mutex::new(None);
static GPU_OK: OnceCell<bool> = OnceCell::new();

fn nvml() -> Option<&'static nvml_wrapper::Nvml> {
    NVML.get_or_init(|| nvml_wrapper::Nvml::init().ok()).as_ref()
}

/// True se há GPU NVIDIA com driver (mesmo que as bibliotecas CUDA ainda não estejam instaladas).
pub fn has_nvidia_gpu() -> bool {
    *GPU_OK.get_or_init(|| nvml().and_then(|n| n.device_count().ok()).unwrap_or(0) > 0)
}

/// True se dá para transcrever em CUDA agora: build com CUDA, GPU com driver e bibliotecas resolvíveis.
pub fn is_cuda_available() -> bool {
    let mut g = CUDA_OK.lock();
    *g.get_or_insert_with(|| cfg!(feature = "cuda") && has_nvidia_gpu() && crate::runtime::cuda_libs_ready())
}

/// GPU NVIDIA presente, mas sem as bibliotecas CUDA: o pacote GPU pode ser baixado.
pub fn gpu_pack_needed() -> bool {
    cfg!(feature = "cuda") && crate::gpu_pack::platform_key().is_some() && has_nvidia_gpu() && !is_cuda_available()
}

/// Reavalia depois de instalar o pacote GPU.
pub fn refresh_cuda() -> bool {
    crate::runtime::activate_cuda_dirs();
    *CUDA_OK.lock() = None;
    is_cuda_available()
}

pub fn get_gpu_name() -> String {
    match nvml().and_then(|n| n.device_by_index(0).ok()) {
        Some(d) => d.name().unwrap_or_else(|_| "CUDA GPU".into()),
        None => {
            if is_cuda_available() {
                "CUDA GPU".into()
            } else {
                "—".into()
            }
        }
    }
}

/// Versão do driver NVIDIA.
pub fn driver_version() -> Option<String> {
    nvml()?.sys_driver_version().ok()
}

pub fn get_gpu_info() -> Option<GpuInfo> {
    let d = nvml()?.device_by_index(0).ok()?;
    let m = d.memory_info().ok()?;
    Some(GpuInfo { used_mb: m.used as f64 / 1048576.0, total_mb: m.total as f64 / 1048576.0, name: get_gpu_name() })
}

pub fn get_total_vram_mb() -> f64 {
    get_gpu_info().map(|i| i.total_mb).unwrap_or(0.0)
}
