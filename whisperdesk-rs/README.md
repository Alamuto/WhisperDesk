<div align="center">

<img src="assets/icon.png" width="96" alt="WhisperDesk">

# WhisperDesk (Rust + gpui)

**Transcrição de áudio e vídeo 100% local, com Whisper — reescrita nativa em Rust com a interface em [gpui](https://www.gpui.rs/).**

Seu áudio nunca sai do computador.

![Rust](https://img.shields.io/badge/Rust-stable-000000?logo=rust)
![gpui 0.2](https://img.shields.io/badge/UI-gpui%200.2-7C5CFF)
![CTranslate2](https://img.shields.io/badge/motor-CTranslate2-4B8BBE)
![CUDA 12](https://img.shields.io/badge/GPU-CUDA%2012-76B900?logo=nvidia&logoColor=white)
![Windows 10/11 x64](https://img.shields.io/badge/Windows-10%20%7C%2011%20x64-0078D6?logo=windows)
![Versão 2.3.0](https://img.shields.io/badge/vers%C3%A3o-2.3.0-7C5CFF)
[![CI](https://github.com/Alamuto/whisperdesk-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/Alamuto/whisperdesk-rs/actions/workflows/ci.yml)
![Licença MIT](https://img.shields.io/badge/licen%C3%A7a-MIT-informational)

**[⬇ Baixar para Windows (instalador ou portátil)](../../releases/latest)**

<br>

<img src="docs/screenshot.png" width="900" alt="WhisperDesk mostrando uma transcrição com player de forma de onda e o histórico aberto, no tema escuro">

</div>

> **English summary** — A native Rust port of [WhisperDesk](https://github.com/Alamuto/WhisperDesk), the private,
> offline desktop transcriber, with the same features and look, rebuilt on gpui (Zed's GPU-accelerated UI framework)
> and CTranslate2 through `ct2rs`. Drop in an audio or video file and get a timestamped transcript with a synced
> waveform player, search, confidence colors, suggestions for doubtful passages, speaker identification, live
> microphone transcription, a queue and export to SRT/VTT/TXT/JSON/CSV. Long recordings are split at silences and
> journaled to disk, so pausing, closing or crashing never loses finished work. No Python, no Qt, one executable.

---

## Sumário

- [O que é](#o-que-é)
- [Recursos](#recursos)
- [Diferenças em relação à versão Python](#diferenças-em-relação-à-versão-python)
- [Instalação](#instalação)
- [Linha de comando](#linha-de-comando)
- [Compilar](#compilar)
- [Modelos](#modelos)
- [Onde ficam os dados](#onde-ficam-os-dados)
- [Arquitetura](#arquitetura)
- [Licenças](#licenças)

## O que é

Esta é a reescrita do [WhisperDesk](https://github.com/Alamuto/WhisperDesk) em Rust, mantendo a mesma
funcionalidade e a mesma estética do original em PySide6 / Qt 6. O modelo Whisper roda pelo CTranslate2 (o mesmo
motor do faster-whisper), a interface é desenhada na GPU pelo gpui e tudo sai num executável nativo: o usuário não
precisa de Python, Qt nem FFmpeg instalados.

## Recursos

- **Arrastar e soltar** em qualquer ponto da janela, "Abrir com" e **instância única** que recebe novos arquivos.
- **Áudio e vídeo**: o pacote traz o FFmpeg (build LGPL), que lê praticamente qualquer formato (Opus, WhatsApp,
  WMA, AVI, WebM, MKV com AC-3/DTS…) e muda a velocidade sem alterar o tom. Sem ele (ao compilar do código), a
  decodificação nativa com Symphonia cobre WAV, MP3, FLAC, AAC/M4A, OGG/Vorbis e MP4.
- **Saída de áudio robusta**: aceita qualquer formato de amostra do driver e acompanha a troca do dispositivo padrão
  (fone conectado, HDMI, Bluetooth) sem reiniciar o app.
- **Arquivos longos** divididos em blocos cortados nos silêncios (Silero VAD v6). Cada bloco concluído vai para um
  diário SQLite: dá para pausar, fechar o app ou sobreviver a uma queda e retomar do último bloco.
- **Worker em processo separado**: um travamento do modelo nunca derruba a interface.
- **Transcrição ou tradução para inglês**, em ~100 idiomas com detecção automática. O large-v3-turbo não traduz:
  com ele selecionado, a tradução usa o large-v3 na GPU ou o medium na CPU (baixados no primeiro uso).
- **Revisão contextual**: trechos de baixa confiança são retranscritos com a conversa ao redor como contexto e
  aparecem como sugestões que você aceita ou mantém, uma a uma ou todas de vez.
- **Identificação de falantes** local (embeddings WeSpeaker ResNet34 + agrupamento aglomerativo).
- **Transcrição ao vivo** do microfone, do áudio do computador (reuniões, vídeos) ou dos dois juntos.
- **Fila** de vários arquivos, transcritos um depois do outro.
- **Player sincronizado** com forma de onda, velocidade de reprodução e clique no trecho para pular até ele.
- **Busca** na transcrição, **cores por confiança**, **edição do texto** e filtro de alucinações comuns do Whisper.
- **Vocabulário**: nomes, siglas e termos técnicos que o modelo deve escrever certo (vão para o Whisper como
  *hotwords*, na transcrição de arquivos, no modo ao vivo e na revisão).
- **Exportação** para SRT, WebVTT, TXT (com ou sem tempos), JSON com palavras, CSV, Markdown e Word (.docx), estes
  dois em parágrafos por falante e pausa, com tempos.
- **Linha de comando** (`whisperdesk-cli`) para transcrever em scripts e em lote.
- **Histórico** pesquisável pelo nome e pelo texto das transcrições (sem diferenciar maiúsculas nem acentos); ao abrir um resultado, a busca já fica marcada na transcrição.
- **Desfazer e refazer** (Ctrl+Z / Ctrl+Y) as edições da transcrição: texto, sugestões aceitas ou recusadas e falantes.
- **Ajuste na primeira execução**: o app olha a placa NVIDIA (e a memória dela) ou o processador e a RAM e recomenda
  o modelo que roda bem ali; com placa NVIDIA, já oferece baixar o pacote CUDA.
- **Copiar diagnóstico** (menu ⋯): versão, sistema, GPU, modelos e o fim do log para colar num relato de problema, sem nomes de arquivo nem texto transcrito.
- **Aviso de nova versão**: uma vez por dia o app consulta o último release no GitHub e, se houver versão nova,
  oferece abrir a página de download. Dá para desligar ou verificar na hora pelo menu "⋯".
- **Temas claro e escuro** e interface em 10 idiomas: inglês, chinês, hindi, espanhol, francês, árabe, alemão,
  russo, turco e português.

## Diferenças em relação à versão Python

- **GPU sem cuDNN.** O Conv1D na GPU usa a implementação própria do CTranslate2 (im2col + cuBLAS), então o pacote
  de GPU baixado pelo app traz só o cuBLAS, e o executável abre normalmente em PCs sem placa NVIDIA.
- **Testado no Windows 10/11 x64.** O código tem os caminhos de Linux e macOS, mas ainda não foi compilado nem
  testado nesses sistemas.
- **Substitui a versão Python**: se ela estiver instalada, o instalador oferece desinstalá-la, mantendo modelos,
  histórico e configurações, que as duas compartilham. Quem preferir manter as duas fica com pasta, atalhos e
  "Abrir com" próprios, e esta aparece como "WhisperDesk (Rust)". Os modos de linha de comando `--selftest` / `--selftest-transcribe` do original não foram
  portados.
- **gpui com patch.** O `vendor/gpui` é o gpui 0.2.2 com uma correção para um pânico no truncamento de texto.
- **Árabe** é moldado (formas de apresentação) e reordenado pelo algoritmo bidi do Unicode antes de chegar ao
  gpui, que no Windows desenha todo texto da esquerda para a direita.

## Instalação

Baixe em [Releases](../../releases/latest) (Windows 10/11 x64):

- **`WhisperDesk-rs-<versão>-setup-x64.exe`** — instalador por usuário, sem pedir administrador; opcionalmente
  adiciona o WhisperDesk ao "Abrir com" de arquivos de áudio e vídeo.
- **`WhisperDesk-rs-<versão>-portable-x64.zip`** — a mesma pasta, para descompactar e rodar.

Os dois são completos: trazem o ONNX Runtime, o Silero VAD e o runtime do Visual C++, então não é preciso instalar
mais nada. Só o modelo Whisper escolhido é baixado, uma vez, no primeiro uso.

## Linha de comando

O `whisperdesk-cli.exe`, na pasta do app, transcreve sem abrir a janela. O instalador põe essa pasta no PATH
(opção marcada por padrão; desmarcar numa reinstalação ou desinstalar tira), então basta abrir um terminal novo.
Usa a configuração salva na interface (modelo, idioma, dispositivo, vocabulário…) e as opções da linha de comando por
cima:

```powershell
whisperdesk-cli reuniao.mp4 -f docx,srt -o atas\ --vocabulary "Guaratinguetá, Valquíria"
```

O progresso vai para o stderr e o caminho de cada arquivo gravado para o stdout. O trabalho fica no mesmo histórico
da interface: Ctrl+C pausa, e o mesmo comando de novo continua de onde parou; um arquivo já transcrito com a mesma
configuração só é exportado de novo (`--force` refaz). Códigos de saída: 0 pronto, 1 erro, 2 argumentos
inválidos, 3 pausado. `whisperdesk-cli --help` lista as opções.

### Aceleração por GPU

Com uma placa NVIDIA (GTX 10xx a RTX 50xx, driver recente), o app oferece na primeira abertura baixar as
bibliotecas cuBLAS (~527 MB, uma única vez) e passa a transcrever na GPU, em float16, voltando para a CPU se faltar
memória de vídeo. Numa RTX 4070 SUPER, 20 minutos de áudio levam cerca de 14 s com o `large-v3-turbo`. Sem placa
NVIDIA, tudo roda na CPU, sem download extra.

Na CPU, as multiplicações de matrizes usam o oneDNN, com um thread por núcleo físico (até 16). Num Ryzen 9 7950X3D,
1 minuto de áudio em int8 leva cerca de 18 s com o `large-v3-turbo` e 25 s com o `medium`.

## Compilar

### Pré-requisitos (Windows)

- [Rust](https://rustup.rs/) estável, alvo `x86_64-pc-windows-msvc`.
- Visual Studio 2022 Build Tools com a carga de trabalho **Desenvolvimento para desktop com C++**, incluindo
  **CMake** e **Clang/LLVM** (usados para compilar o CTranslate2).

```powershell
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --add Microsoft.VisualStudio.Component.VC.CMake.Project --add Microsoft.VisualStudio.Component.VC.Llvm.Clang --includeRecommended"
```

### Build

O `dev.ps1` coloca o CMake e o LLVM das Build Tools no `PATH` (ajuste o caminho no script se a instalação não
estiver no lugar padrão):

```powershell
. .\dev.ps1
cargo build --release
```

O executável fica em `target\release\WhisperDesk.exe`, com o `onnxruntime.dll` copiado ao lado pelo `build.rs`.
A primeira compilação demora, porque o CTranslate2 é compilado do código-fonte.

Com aceleração NVIDIA (exige o CUDA Toolkit 12: `winget install Nvidia.CUDA --version 12.9`). O `-Cuda` monta o
ambiente do Visual C++ com Ninja e define as arquiteturas de GPU (`CUDAARCHS`):

```powershell
. .\dev.ps1 -Cuda
cargo build --release --features cuda
```

### Pacote de distribuição

Com o [Inno Setup 6](https://jrsoftware.org/isinfo.php) instalado (`winget install JRSoftware.InnoSetup`):

```powershell
.\package.ps1
```

Compila com CUDA (use `-CpuOnly` para um build só de CPU) e gera em `dist\` a pasta do app, o `.zip` portátil e o
instalador.

O oneDNN e as demais dependências C++ são compilados pelo cargo com o CRT estático, por meio do toolchain do CMake em
[`cmake/msvc-static-crt.cmake`](cmake/msvc-static-crt.cmake) (definido em `.cargo/config.toml`).

### Testes

```powershell
cargo test --release --bin WhisperDesk
```

### CI e releases

O GitHub Actions ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) roda os testes a cada push e pull request.
Numa tag `v*` igual à versão do `Cargo.toml`, ele instala o CUDA Toolkit, roda o `package.ps1` e anexa o instalador,
o zip portátil e o `SHA256SUMS.txt` ao release da tag, criando-o como rascunho se ainda não existir:

```powershell
git tag v2.3.0
git push origin v2.3.0
```

O FFmpeg usado pelo pacote vem do pré-release [`deps-ffmpeg-9.1`](../../releases/tag/deps-ffmpeg-9.1), uma cópia fixa
da build do BtbN (que apaga as builds diárias antigas), conferida pelo SHA-256.

## Modelos

Os modelos Whisper são baixados do Hugging Face na primeira vez que são usados, assim como o modelo de falantes.
Fora esses downloads, o único acesso à rede é o aviso de nova versão (desligável no menu), que só lê o número do
último release no GitHub. O áudio e as transcrições nunca saem do computador. Modelos já presentes no cache do Hugging Face são reaproveitados.

| Modelo           | Download |
| ---------------- | -------: |
| `tiny`           |   ~75 MB |
| `base`           |  ~145 MB |
| `small`          |  ~484 MB |
| `medium`         |  ~1,5 GB |
| `large-v3-turbo` |  ~1,6 GB |
| `large-v2`       |  ~3,1 GB |
| `large-v3`       |  ~3,1 GB |

O padrão é o `large-v3-turbo`.

## Onde ficam os dados

| O quê                         | Windows                               | Linux                              | macOS                                     |
| ----------------------------- | ------------------------------------- | ---------------------------------- | ----------------------------------------- |
| Configurações (`config.json`) | `%APPDATA%\WhisperDesk`               | `~/.config/WhisperDesk`            | `~/Library/Application Support/WhisperDesk` |
| Modelos, trabalhos, logs      | `%LOCALAPPDATA%\WhisperDesk`          | `~/.local/share/WhisperDesk`       | `~/Library/Application Support/WhisperDesk` |

São as mesmas pastas da versão Python: configurações, modelos e histórico são compartilhados entre as duas.

## Arquitetura

```
src/
├── main.rs          entrada: interface, --worker / --live como processo filho, ou --transcribe
├── cli.rs           linha de comando (--transcribe)
├── bin/whisperdesk-cli.rs  lançador de console da linha de comando
├── config.rs        configurações persistentes
├── paths.rs         pastas de dados por sistema
├── gpu_pack.rs      detecção e pacote de bibliotecas da GPU
├── app_core/        player de áudio, monitor de GPU, instância única
├── pipeline/        o motor
│   ├── media.rs         decodificação (Symphonia / FFmpeg) e reamostragem
│   ├── vad.rs           Silero VAD (ONNX Runtime)
│   ├── planner.rs       divisão em blocos nos silêncios
│   ├── journal.rs       diário SQLite dos trabalhos
│   ├── whisper.rs       CTranslate2 via ct2rs-sys
│   ├── worker.rs        processo de transcrição
│   ├── live_worker.rs   transcrição do microfone
│   ├── refine.rs        revisão contextual dos trechos duvidosos
│   ├── vocabulary.rs    vocabulário do usuário (hotwords)
│   ├── diarize.rs       identificação de falantes
│   ├── hallucination.rs filtro de alucinações
│   ├── document.rs      Markdown e Word (.docx) em parágrafos
│   └── exporters.rs     SRT, VTT, TXT, JSON, CSV, MD, DOCX
├── gui/             interface em gpui (janela, painéis, menus, diálogos, tema, animações)
└── utils/           i18n, moldagem de árabe, forma de onda, integração com o desktop
```

## Licenças

O WhisperDesk é distribuído sob a [licença MIT](LICENSE). Os componentes de terceiros — CTranslate2, ONNX Runtime,
Silero VAD, gpui, os modelos Whisper e WeSpeaker e as demais dependências — mantêm as próprias licenças; veja
[`packaging/THIRD_PARTY_NOTICES.txt`](packaging/THIRD_PARTY_NOTICES.txt).
