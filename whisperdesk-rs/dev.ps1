# Ambiente de build: CMake e LLVM das Build Tools do Visual Studio no PATH.
# Com -Cuda: ambiente do Visual C++ (vcvars64) + Ninja + CUDA Toolkit, para `cargo build --features cuda`.
# (O gerador do Visual Studio exigiria a integração do CUDA instalada nas Build Tools; o Ninja não.)
param([switch]$Cuda)
# O Visual Studio 2022 (Build Tools ou qualquer edição, como a Enterprise dos runners do GitHub) é achado
# pelo vswhere; o LLVM vem dele ou, se faltar, da instalação avulsa em C:\Program Files\LLVM.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = if (Test-Path $vswhere) {
    & $vswhere -latest -products * -version "[17.0,18.0)" -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
}
if (-not $vs) { $vs = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools" }
$llvm = "$vs\VC\Tools\Llvm\x64\bin"
if (-not (Test-Path "$llvm\libclang.dll") -and (Test-Path "$env:ProgramFiles\LLVM\bin\libclang.dll")) { $llvm = "$env:ProgramFiles\LLVM\bin" }
$env:PATH = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin;$llvm;$env:PATH"
$env:LIBCLANG_PATH = $llvm
$env:CMAKE_GENERATOR = "Visual Studio 17 2022"
if ($Cuda) {
    cmd /c "`"$vs\VC\Auxiliary\Build\vcvars64.bat`" >nul && set" | ForEach-Object {
        if ($_ -match '^([^=]+)=(.*)$') { Set-Item "env:$($Matches[1])" $Matches[2] }
    }
    $env:PATH = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja;$env:PATH"
    $env:CMAKE_GENERATOR = "Ninja"
    if (-not $env:CUDA_PATH) {
        $env:CUDA_PATH = (Get-ChildItem "C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA\v12*" -Directory | Sort-Object Name | Select-Object -Last 1).FullName
    }
    $env:PATH = "$env:CUDA_PATH\bin;$env:PATH"
    # GTX 10xx, RTX 20xx, A100, RTX 30xx, RTX 40xx, RTX 50xx (+ PTX do 12.0 para placas futuras).
    # O CTranslate2 do ct2rs-sys usa CMAKE_CUDA_ARCHITECTURES, que o CMake inicializa a partir de CUDAARCHS.
    if (-not $env:CUDAARCHS) { $env:CUDAARCHS = "61-real;75-real;80-real;86-real;89-real;120" }
}
