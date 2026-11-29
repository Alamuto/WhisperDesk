# Gera o pacote de distribuição para Windows x64:
#   dist\WhisperDesk\                         pasta do app (portátil)
#   dist\WhisperDesk-rs-<versão>-portable-x64.zip
#   dist\WhisperDesk-rs-<versão>-setup-x64.exe (Inno Setup 6)
# Uso:  .\package.ps1 [-SkipBuild] [-CpuOnly]
# Por padrão compila com aceleração NVIDIA (exige o CUDA Toolkit 12); o executável abre normalmente em PCs sem
# GPU, e as bibliotecas cuBLAS são baixadas pelo próprio app só quando há placa NVIDIA.
param([switch]$SkipBuild, [switch]$CpuOnly)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $SkipBuild) {
    if ($CpuOnly) {
        . .\dev.ps1
        cargo build --release
    } else {
        . .\dev.ps1 -Cuda
        cargo build --release --features cuda
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo build falhou" }
}

$dist = Join-Path $PSScriptRoot 'dist'
$app = Join-Path $dist 'WhisperDesk'
if (Test-Path $dist) { Remove-Item -Recurse -Force $dist }
New-Item -ItemType Directory -Force "$app\assets" | Out-Null

Copy-Item target\release\WhisperDesk.exe $app
Copy-Item vendor\onnxruntime\* $app
Copy-Item assets\silero_vad_v6.onnx, assets\i18n.json "$app\assets"
Copy-Item LICENSE, packaging\THIRD_PARTY_NOTICES.txt $app

# O onnxruntime.dll depende do runtime do Visual C++: vai junto (implantação local permitida pela licença
# do Visual C++ Redistributable), para funcionar num Windows sem o pacote instalado.
$vsAll = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -all -products * -property installationPath
$crt = $vsAll | ForEach-Object { Get-ChildItem "$_\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT" -Directory -ErrorAction SilentlyContinue } |
    Sort-Object FullName | Select-Object -Last 1
if (-not $crt) { throw "Microsoft.VC14x.CRT não encontrado nas Build Tools" }
foreach ($n in 'msvcp140.dll', 'msvcp140_1.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
    Copy-Item (Join-Path $crt.FullName $n) $app
}

Compress-Archive -Path $app -DestinationPath "$dist\WhisperDesk-rs-$version-portable-x64.zip" -CompressionLevel Optimal

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "Inno Setup 6 não encontrado (winget install JRSoftware.InnoSetup)" }
& $iscc /Q "/DAppVersion=$version" installer\WhisperDesk.iss
if ($LASTEXITCODE -ne 0) { throw "ISCC falhou" }

Get-ChildItem $dist -File | ForEach-Object { "{0}  {1:N1} MB" -f $_.Name, ($_.Length / 1MB) }
