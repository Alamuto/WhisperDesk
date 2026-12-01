//! Recomendação de modelo e dispositivo para o computador, usada na primeira execução.
//!
//! Na GPU, o maior modelo que cabe na VRAM (o large-v3-turbo em float16 quase sempre; com pouca memória,
//! int8_float16 ou o small). Na CPU, o large-v3-turbo quando há núcleos e RAM para ele andar perto do tempo
//! real; senão o small. Referência medida: num Ryzen 9 7950X3D (16 núcleos) o turbo transcreve a 3,4× o
//! tempo real; a velocidade cai mais ou menos com o número de núcleos físicos, então com menos de 6 ele
//! passaria a levar mais que a duração do áudio.

use crate::pipeline::models::estimate_vram_mb;

/// O que importa do computador para escolher o modelo.
#[derive(Clone, Debug, PartialEq)]
pub struct Hardware {
    /// GPU NVIDIA: nome e VRAM total em MB.
    pub gpu: Option<(String, f64)>,
    /// Este build transcreve na GPU (feature `cuda`).
    pub cuda_build: bool,
    pub cpu: String,
    pub physical_cores: usize,
    pub ram_gb: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recommendation {
    pub model: &'static str,
    /// "cuda" ou "cpu"
    pub device: &'static str,
    pub compute: &'static str,
}

pub fn detect() -> Hardware {
    use super::gpu_monitor as gpu;
    let mut hw = Hardware {
        gpu: gpu::has_nvidia_gpu().then(gpu::get_gpu_info).flatten().map(|i| (i.name, i.total_mb)),
        cuda_build: cfg!(feature = "cuda"),
        cpu: super::diagnostics::cpu_name(),
        physical_cores: num_cpus::get_physical().max(1),
        ram_gb: super::diagnostics::ram_gb(),
    };
    // Depuração: simula outro computador, p.ex. WD_DEBUG_HW="gpu=0,cores=4,ram=8" (gpu em MB; 0 = sem placa)
    if let Ok(spec) = std::env::var("WD_DEBUG_HW") {
        apply_debug(&mut hw, &spec);
    }
    hw
}

fn apply_debug(hw: &mut Hardware, spec: &str) {
    for (k, v) in spec.split(',').filter_map(|kv| kv.split_once('=')) {
        let n = v.trim().parse::<f64>().unwrap_or(0.0);
        match k.trim() {
            "gpu" if n > 0.0 => hw.gpu = Some(("NVIDIA (simulada)".into(), n)),
            "gpu" => hw.gpu = None,
            "cores" => hw.physical_cores = (n as usize).max(1),
            "ram" => hw.ram_gb = Some(n),
            _ => {}
        }
    }
}

/// Fração da VRAM que o modelo pode ocupar (o resto fica para o sistema e outros programas).
const VRAM_SHARE: f64 = 0.9;
/// Lote que o turbo em float16 deve caber para valer a pena (o worker tenta 16 e 8).
const GPU_BATCH: i64 = 8;
const CPU_TURBO_MIN_CORES: usize = 6;
const CPU_TURBO_MIN_RAM_GB: f64 = 7.5;

pub fn recommend(hw: &Hardware) -> Recommendation {
    if let (true, Some((_, vram))) = (hw.cuda_build, &hw.gpu) {
        let room = (*vram * VRAM_SHARE) as i64;
        let gpu_options = [
            ("large-v3-turbo", "float16", GPU_BATCH),
            ("large-v3-turbo", "int8_float16", 1),
            ("small", "float16", 1),
        ];
        if let Some(&(model, compute, _)) = gpu_options.iter().find(|(m, c, b)| estimate_vram_mb(m, c, *b) <= room) {
            return Recommendation { model, device: "cuda", compute };
        }
    }
    // CPU: a precisão é sempre int8 (o worker ignora a escolhida); fica float16 para quando houver GPU
    let ram_ok = hw.ram_gb.is_none_or(|g| g >= CPU_TURBO_MIN_RAM_GB);
    let model = if hw.physical_cores >= CPU_TURBO_MIN_CORES && ram_ok { "large-v3-turbo" } else { "small" };
    Recommendation { model, device: "cpu", compute: "float16" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hw(gpu_mb: Option<f64>, cores: usize, ram: f64) -> Hardware {
        Hardware {
            gpu: gpu_mb.map(|m| ("NVIDIA".to_string(), m)),
            cuda_build: true,
            cpu: "CPU".into(),
            physical_cores: cores,
            ram_gb: Some(ram),
        }
    }

    fn rec(model: &'static str, device: &'static str, compute: &'static str) -> Recommendation {
        Recommendation { model, device, compute }
    }

    #[test]
    fn gpu_gets_the_largest_model_that_fits() {
        assert_eq!(recommend(&hw(Some(12_282.0), 16, 64.0)), rec("large-v3-turbo", "cuda", "float16"));
        assert_eq!(recommend(&hw(Some(4_096.0), 4, 8.0)), rec("large-v3-turbo", "cuda", "float16"));
        assert_eq!(recommend(&hw(Some(3_072.0), 4, 8.0)), rec("large-v3-turbo", "cuda", "int8_float16"));
        assert_eq!(recommend(&hw(Some(2_048.0), 4, 8.0)), rec("large-v3-turbo", "cuda", "int8_float16"));
        assert_eq!(recommend(&hw(Some(1_536.0), 4, 8.0)), rec("small", "cuda", "float16"));
        // 1 GB não comporta nem o small: CPU
        assert_eq!(recommend(&hw(Some(1_024.0), 8, 16.0)), rec("large-v3-turbo", "cpu", "float16"));
    }

    #[test]
    fn cpu_uses_turbo_only_with_enough_cores_and_ram() {
        assert_eq!(recommend(&hw(None, 16, 32.0)).model, "large-v3-turbo");
        assert_eq!(recommend(&hw(None, 6, 8.0)).model, "large-v3-turbo");
        assert_eq!(recommend(&hw(None, 4, 16.0)).model, "small");
        assert_eq!(recommend(&hw(None, 8, 4.0)).model, "small");
        assert_eq!(recommend(&hw(None, 8, 8.0)).device, "cpu");
        // sem saber a RAM, decide pelos núcleos
        let mut h = hw(None, 8, 0.0);
        h.ram_gb = None;
        assert_eq!(recommend(&h).model, "large-v3-turbo");
    }

    #[test]
    fn debug_spec_overrides_detection() {
        let mut h = hw(Some(12_000.0), 16, 64.0);
        apply_debug(&mut h, "gpu=0, cores=4,ram=8,x");
        assert_eq!((h.gpu.clone(), h.physical_cores, h.ram_gb), (None, 4, Some(8.0)));
        apply_debug(&mut h, "gpu=2048");
        assert_eq!(h.gpu.map(|g| g.1), Some(2048.0));
    }

    #[test]
    fn build_without_cuda_ignores_the_gpu() {
        let mut h = hw(Some(24_000.0), 4, 16.0);
        h.cuda_build = false;
        assert_eq!(recommend(&h), rec("small", "cpu", "float16"));
    }
}
