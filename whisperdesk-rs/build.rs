use std::path::PathBuf;

fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../assets/icon.ico");
        res.set("ProductName", "WhisperDesk");
        res.set("FileDescription", "WhisperDesk");
        res.set("CompanyName", "WhisperDesk");
        res.set("LegalCopyright", "MIT License");
        res.set_manifest_file("../packaging/WhisperDesk.manifest");
        if let Err(e) = res.compile() {
            println!("cargo:warning=recurso Windows não compilado: {e}");
        }
    }
    // Copia o ONNX Runtime (carregado dinamicamente) para a pasta do executável.
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    // OUT_DIR = target/<profile>/build/<pkg>/out → sobe 3 níveis
    if let Some(profile_dir) = out.ancestors().nth(3) {
        let vendor = PathBuf::from("vendor/onnxruntime");
        if let Ok(rd) = std::fs::read_dir(&vendor) {
            for e in rd.flatten() {
                let dst = profile_dir.join(e.file_name());
                let need = match (std::fs::metadata(e.path()), std::fs::metadata(&dst)) {
                    (Ok(a), Ok(b)) => a.len() != b.len(),
                    _ => true,
                };
                if need {
                    let _ = std::fs::copy(e.path(), &dst);
                }
            }
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=vendor/onnxruntime");
}
