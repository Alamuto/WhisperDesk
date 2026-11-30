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

Copy-Item target\release\WhisperDesk.exe, target\release\whisperdesk-cli.exe $app
Copy-Item vendor\onnxruntime\* $app
Copy-Item assets\silero_vad_v6.onnx, assets\i18n.json "$app\assets"
Copy-Item LICENSE, packaging\THIRD_PARTY_NOTICES.txt $app
Copy-Item packaging\licenses $app -Recurse

# FFmpeg LGPL (build fixada do BtbN, SHA-256 conferido): sem ele o app só lê WAV/MP3/FLAC/OGG Vorbis/AAC
# pelo decodificador nativo (sem Opus, WMA, AVI, WebM, AC3) e a velocidade alterada muda o tom.
# Fica em ffmpeg\ (o app procura ali), com as DLLs ao lado do ffmpeg.exe, separado do onnxruntime.
# O BtbN apaga as builds diárias antigas: o zip (autobuild-2026-11-29-12-41) é baixado da cópia fixa no
# pré-release deps-ffmpeg-9.1 deste repositório.
$ffUrl = 'https://github.com/Alamuto/whisperdesk-rs/releases/download/deps-ffmpeg-9.1/ffmpeg-n9.1-7-gb19b76de55-win64-lgpl-shared-9.1.zip'
$ffSha = '5f152750d3d12fe64f80c370be7b20846f5fb1f623e5fd114f3529fd21b31361'
$ffDir = Join-Path $PSScriptRoot 'vendor\ffmpeg'
$ffFiles = 'ffmpeg.exe', 'ffprobe.exe', 'avcodec-63.dll', 'avdevice-63.dll', 'avfilter-12.dll', 'avformat-63.dll',
    'avutil-61.dll', 'swresample-7.dll', 'swscale-10.dll', 'LICENSE.txt'
if (@($ffFiles | Where-Object { -not (Test-Path (Join-Path $ffDir $_)) }).Count -gt 0) {
    $zip = Join-Path $env:TEMP 'whisperdesk-ffmpeg-lgpl.zip'
    Write-Host "Baixando FFmpeg LGPL..."
    Invoke-WebRequest $ffUrl -OutFile $zip -UseBasicParsing
    $got = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
    if ($got -ne $ffSha) { Remove-Item $zip; throw "SHA-256 do FFmpeg não confere: $got" }
    $tmp = Join-Path $env:TEMP 'whisperdesk-ffmpeg-x'
    if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
    Expand-Archive $zip $tmp
    $root = Get-ChildItem $tmp -Directory | Select-Object -First 1
    New-Item -ItemType Directory -Force $ffDir | Out-Null
    foreach ($n in $ffFiles) {
        $src = if ($n -eq 'LICENSE.txt') { Join-Path $root.FullName $n } else { Join-Path $root.FullName "bin\$n" }
        Copy-Item $src $ffDir
    }
    Remove-Item -Recurse -Force $tmp, $zip
}
New-Item -ItemType Directory -Force "$app\ffmpeg" | Out-Null
foreach ($n in $ffFiles) { Copy-Item (Join-Path $ffDir $n) "$app\ffmpeg" }

# O onnxruntime.dll depende do runtime do Visual C++: vai junto (implantação local permitida pela licença
# do Visual C++ Redistributable), para funcionar num Windows sem o pacote instalado.
$vsAll = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -all -products * -property installationPath
$crt = $vsAll | ForEach-Object { Get-ChildItem "$_\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT" -Directory -ErrorAction SilentlyContinue } |
    Sort-Object FullName | Select-Object -Last 1
if (-not $crt) { throw "Microsoft.VC14x.CRT não encontrado nas Build Tools" }
foreach ($n in 'msvcp140.dll', 'msvcp140_1.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') {
    Copy-Item (Join-Path $crt.FullName $n) $app
}
# O OpenMP do Visual C++ (vcomp140.dll), usado pelo oneDNN e pelo CTranslate2 na CPU: sem ele o
# WhisperDesk.exe nem abre. Vem da mesma versão do redistribuível que o CRT acima.
$omp = Join-Path (Split-Path $crt.FullName) ($crt.Name -replace '\.CRT$', '.OpenMP')
if (-not (Test-Path "$omp\vcomp140.dll")) { throw "vcomp140.dll não encontrado em $omp" }
Copy-Item "$omp\vcomp140.dll" $app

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
