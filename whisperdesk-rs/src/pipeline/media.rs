//! Mídia: probe, extração do WAV de trabalho, picos para a forma de onda e leitura em streaming
//! (também usada pelo player).
//!
//! Decodificação nativa via Symphonia (MP3, AAC, FLAC, WAV, Ogg/Vorbis, ALAC, MP4/MKV com esses codecs);
//! para o resto (Opus, AC-3, DTS, vídeo com trilhas exóticas) usa o FFmpeg do sistema, se existir.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::Result;
use rubato::Resampler as _;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

pub const SR: u32 = 16_000;

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct AudioError {
    pub code: String,
    pub message: String,
}

impl AudioError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cancelado")]
pub struct Cancelled;

#[derive(Clone, Debug, PartialEq)]
pub struct AudioStream {
    /// índice absoluto no container
    pub index: i64,
    pub codec: String,
    pub channels: u32,
    pub layout: String,
    pub sample_rate: u32,
    pub language: Option<String>,
    pub title: Option<String>,
    pub start_time: f64,
    pub duration: Option<f64>,
}

impl AudioStream {
    pub fn describe(&self) -> String {
        let mut parts = vec![format!("#{}", self.index), self.codec.clone()];
        if let Some(l) = &self.language {
            parts.push(l.clone());
        }
        if !self.layout.is_empty() {
            parts.push(self.layout.clone());
        } else if self.channels > 0 {
            parts.push(format!("{}ch", self.channels));
        }
        if let Some(t) = &self.title {
            parts.push(format!("“{t}”"));
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug)]
pub struct ProbeInfo {
    pub path: String,
    pub duration: f64,
    pub format_name: String,
    pub size_bytes: u64,
    pub audio_streams: Vec<AudioStream>,
    pub has_video: bool,
}

impl ProbeInfo {
    pub fn default_stream(&self) -> &AudioStream {
        &self.audio_streams[0]
    }
}

// ---------------------------------------------------------------------------
// FFmpeg externo (opcional)

fn exe_name(n: &str) -> String {
    if cfg!(windows) {
        format!("{n}.exe")
    } else {
        n.to_string()
    }
}

fn find_tool(name: &str) -> Option<PathBuf> {
    let exe = exe_name(name);
    if let Ok(me) = std::env::current_exe() {
        if let Some(d) = me.parent() {
            for c in [d.join(&exe), d.join("bin").join(&exe), d.join("ffmpeg").join(&exe)] {
                if c.is_file() {
                    return Some(c);
                }
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(&exe)).find(|p| p.is_file())
}

pub fn ffmpeg_path() -> Option<PathBuf> {
    static P: once_cell::sync::OnceCell<Option<PathBuf>> = once_cell::sync::OnceCell::new();
    P.get_or_init(|| find_tool("ffmpeg")).clone()
}

pub fn ffprobe_path() -> Option<PathBuf> {
    static P: once_cell::sync::OnceCell<Option<PathBuf>> = once_cell::sync::OnceCell::new();
    P.get_or_init(|| find_tool("ffprobe")).clone()
}

fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

pub fn backend_version() -> String {
    let ff = ffmpeg_path().map(|p| p.display().to_string()).unwrap_or_else(|| "ausente".into());
    format!("Symphonia 0.5 (nativo) + FFmpeg externo: {ff}")
}

fn probe_ffprobe(path: &str) -> Option<ProbeInfo> {
    let exe = ffprobe_path()?;
    let out = no_window(Command::new(exe).args([
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        path,
    ]))
    .stdin(Stdio::null())
    .output()
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let mut streams = Vec::new();
    let mut has_video = false;
    for s in v["streams"].as_array()? {
        let typ = s["codec_type"].as_str().unwrap_or("");
        if typ == "video" && s["disposition"]["attached_pic"].as_i64().unwrap_or(0) == 0 {
            has_video = true;
        }
        if typ != "audio" {
            continue;
        }
        let tags = &s["tags"];
        let tag = |k: &str| -> Option<String> {
            tags.as_object()?.iter().find(|(kk, _)| kk.to_lowercase() == k).and_then(|(_, v)| v.as_str()).map(String::from)
        };
        let f = |k: &str| s[k].as_str().and_then(|x| x.parse::<f64>().ok());
        let layout = s["channel_layout"].as_str().unwrap_or("").to_string();
        streams.push(AudioStream {
            index: s["index"].as_i64().unwrap_or(0),
            codec: s["codec_name"].as_str().unwrap_or("?").to_string(),
            channels: s["channels"].as_u64().unwrap_or(0) as u32,
            layout: if layout == "unknown" { String::new() } else { layout },
            sample_rate: s["sample_rate"].as_str().and_then(|x| x.parse().ok()).unwrap_or(0),
            language: tag("language"),
            title: tag("title"),
            start_time: f("start_time").filter(|x| *x >= 0.0).unwrap_or(0.0),
            duration: f("duration").filter(|x| *x >= 0.0),
        });
    }
    let fmt = &v["format"];
    let mut duration = fmt["duration"].as_str().and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
    if duration <= 0.0 {
        duration = streams.iter().filter_map(|s| s.duration).find(|d| *d > 0.0).unwrap_or(0.0);
    }
    Some(ProbeInfo {
        path: path.into(),
        duration,
        format_name: fmt["format_name"].as_str().unwrap_or("").to_string(),
        size_bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        audio_streams: streams,
        has_video,
    })
}

// ---------------------------------------------------------------------------
// Symphonia

fn open_symphonia(path: &str) -> Result<Box<dyn FormatReader>, AudioError> {
    let f = File::open(path).map_err(|_| AudioError::new("FILE_NOT_FOUND", format!("Arquivo não encontrado: {path}")))?;
    let mss = MediaSourceStream::new(Box::new(f), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
        .map_err(|e| AudioError::new("PROBE_FAILED", format!("Formato não reconhecido ou arquivo corrompido: {e}")))?;
    Ok(probed.format)
}

fn layout_name(ch: u32) -> &'static str {
    match ch {
        1 => "mono",
        2 => "stereo",
        3 => "2.1",
        4 => "quad",
        5 => "5.0",
        6 => "5.1",
        7 => "6.1",
        8 => "7.1",
        _ => "",
    }
}

fn probe_symphonia(path: &str) -> Result<ProbeInfo, AudioError> {
    let fr = open_symphonia(path)?;
    let mut streams = Vec::new();
    let reg = symphonia::default::get_codecs();
    for (i, t) in fr.tracks().iter().enumerate() {
        let cp = &t.codec_params;
        if cp.codec == CODEC_TYPE_NULL || cp.sample_rate.is_none() {
            continue;
        }
        let Some(desc) = reg.get_codec(cp.codec) else { continue };
        let ch = cp.channels.map(|c| c.count() as u32).unwrap_or(0);
        let sr = cp.sample_rate.unwrap_or(0);
        let duration = match (cp.n_frames, cp.time_base) {
            (Some(n), Some(tb)) => {
                let t = tb.calc_time(n);
                Some(t.seconds as f64 + t.frac)
            }
            (Some(n), None) if sr > 0 => Some(n as f64 / sr as f64),
            _ => None,
        };
        let start = match cp.time_base {
            Some(tb) => {
                let t = tb.calc_time(cp.start_ts);
                t.seconds as f64 + t.frac
            }
            None => 0.0,
        };
        streams.push(AudioStream {
            index: i as i64,
            codec: desc.short_name.to_string(),
            channels: ch,
            layout: layout_name(ch).to_string(),
            sample_rate: sr,
            language: t.language.clone().filter(|l| !l.is_empty() && l != "und"),
            title: None,
            start_time: start,
            duration,
        });
    }
    if streams.is_empty() {
        return Err(AudioError::new("NO_AUDIO_STREAM", "O arquivo não contém trilha de áudio decodificável."));
    }
    let mut duration = streams.iter().filter_map(|s| s.duration).find(|d| *d > 0.0).unwrap_or(0.0);
    if duration <= 0.0 {
        duration = measure_duration(path, streams[0].index as usize);
    }
    Ok(ProbeInfo {
        path: path.into(),
        duration,
        format_name: Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default(),
        size_bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        audio_streams: streams,
        has_video: false,
    })
}

/// Para fluxos sem duração no cabeçalho (ex.: ADTS/MP3 cru): percorre os pacotes (sem decodificar).
fn measure_duration(path: &str, index: usize) -> f64 {
    let Ok(mut fr) = open_symphonia(path) else { return 0.0 };
    let Some(t) = fr.tracks().get(index).cloned() else { return 0.0 };
    let tb = t.codec_params.time_base;
    let sr = t.codec_params.sample_rate.unwrap_or(1) as f64;
    let mut last = 0.0f64;
    while let Ok(p) = fr.next_packet() {
        if p.track_id() != t.id {
            continue;
        }
        let end = p.ts() + p.dur();
        last = last.max(match tb {
            Some(tb) => {
                let x = tb.calc_time(end);
                x.seconds as f64 + x.frac
            }
            None => end as f64 / sr,
        });
    }
    last
}

pub fn probe(path: &str) -> Result<ProbeInfo, AudioError> {
    if !Path::new(path).is_file() {
        return Err(AudioError::new("FILE_NOT_FOUND", format!("Arquivo não encontrado: {path}")));
    }
    if let Some(p) = probe_ffprobe(path) {
        if p.audio_streams.is_empty() {
            return Err(AudioError::new("NO_AUDIO_STREAM", "O arquivo não contém trilha de áudio decodificável."));
        }
        if p.duration <= 0.0 {
            return Err(AudioError::new("NO_DURATION", "Duração indeterminável (arquivo truncado?)."));
        }
        return Ok(p);
    }
    let p = probe_symphonia(path)?;
    if p.duration <= 0.0 {
        return Err(AudioError::new("NO_DURATION", "Duração indeterminável (arquivo truncado?)."));
    }
    Ok(p)
}

// ---------------------------------------------------------------------------
// Leitura PCM em streaming

/// Saída: blocos de amostras intercaladas (`channels` canais) na taxa pedida.
pub trait PcmSource: Send {
    fn next_block(&mut self) -> Result<Option<Vec<f32>>>;
    fn errors(&self) -> usize {
        0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PcmSpec {
    pub rate: u32,
    /// 1 = mono (com downmix centrado no diálogo em 5.1+), 2 = estéreo
    pub channels: usize,
    pub start_s: f64,
    /// fator de velocidade (só no FFmpeg preserva o tom; nativo reamostra)
    pub tempo: f64,
}

impl PcmSpec {
    pub fn mono(rate: u32) -> Self {
        Self { rate, channels: 1, start_s: 0.0, tempo: 1.0 }
    }
}

struct SymSource {
    fr: Box<dyn FormatReader>,
    dec: Box<dyn symphonia::core::codecs::Decoder>,
    track_id: u32,
    spec: PcmSpec,
    in_ch: usize,
    in_rate: u32,
    center_mix: bool,
    rs: Option<rubato::FftFixedIn<f32>>,
    pending: Vec<Vec<f32>>,
    delay: usize,
    done: bool,
    skip_until: Option<u64>,
    errors: usize,
}

impl SymSource {
    fn mix(&self, inter: &[f32]) -> Vec<Vec<f32>> {
        let ch = self.in_ch.max(1);
        let frames = inter.len() / ch;
        let out_ch = self.spec.channels;
        let mut out = vec![Vec::with_capacity(frames); out_ch];
        for f in 0..frames {
            let s = &inter[f * ch..(f + 1) * ch];
            if out_ch == 1 {
                let v = if self.center_mix { 0.6 * s[2] + 0.2 * s[0] + 0.2 * s[1] } else { s.iter().sum::<f32>() / ch as f32 };
                out[0].push(v);
            } else {
                let (l, r) = if ch == 1 {
                    (s[0], s[0])
                } else if self.center_mix {
                    (0.5 * s[0] + 0.35 * s[2], 0.5 * s[1] + 0.35 * s[2])
                } else {
                    (s[0], s[1])
                };
                out[0].push(l);
                out[1].push(r);
            }
        }
        out
    }

    fn feed(&mut self, planar: Vec<Vec<f32>>, out: &mut Vec<Vec<f32>>) -> Result<()> {
        let Some(rs) = self.rs.as_mut() else {
            for (o, p) in out.iter_mut().zip(planar) {
                o.extend(p);
            }
            return Ok(());
        };
        for (pb, p) in self.pending.iter_mut().zip(planar) {
            pb.extend(p);
        }
        loop {
            let need = rs.input_frames_next();
            if self.pending[0].len() < need {
                break;
            }
            let chunk: Vec<Vec<f32>> = self.pending.iter_mut().map(|p| p.drain(..need).collect()).collect();
            let res = rs.process(&chunk, None)?;
            for (o, r) in out.iter_mut().zip(res) {
                o.extend(r);
            }
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut Vec<Vec<f32>>) -> Result<()> {
        if let Some(rs) = self.rs.as_mut() {
            let rest: Vec<Vec<f32>> = std::mem::take(&mut self.pending);
            if !rest[0].is_empty() {
                let res = rs.process_partial(Some(&rest), None)?;
                for (o, r) in out.iter_mut().zip(res) {
                    o.extend(r);
                }
            }
            // empurra o atraso interno do filtro
            let res = rs.process_partial::<Vec<f32>>(None, None)?;
            for (o, r) in out.iter_mut().zip(res) {
                o.extend(r);
            }
            self.pending = vec![Vec::new(); self.spec.channels];
        }
        Ok(())
    }
}

impl PcmSource for SymSource {
    fn next_block(&mut self) -> Result<Option<Vec<f32>>> {
        if self.done {
            return Ok(None);
        }
        let mut out: Vec<Vec<f32>> = vec![Vec::new(); self.spec.channels];
        loop {
            let packet = match self.fr.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.flush(&mut out)?;
                    self.done = true;
                    break;
                }
                Err(SymError::ResetRequired) => {
                    self.dec.reset();
                    continue;
                }
                Err(e) => {
                    log::debug!("symphonia: fim da leitura ({e})");
                    self.flush(&mut out)?;
                    self.done = true;
                    break;
                }
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let ts = packet.ts();
            match self.dec.decode(&packet) {
                Ok(buf) => {
                    let spec = *buf.spec();
                    let ch = spec.channels.count();
                    let mut sb = SampleBuffer::<f32>::new(buf.capacity() as u64, spec);
                    sb.copy_interleaved_ref(buf);
                    let mut samples = sb.samples().to_vec();
                    if let Some(until) = self.skip_until {
                        // seek por amostra: descarta o que vem antes do ponto pedido
                        if ts + (samples.len() / ch.max(1)) as u64 <= until {
                            continue;
                        }
                        if ts < until {
                            let skip = ((until - ts) as usize) * ch;
                            samples.drain(..skip.min(samples.len()));
                        }
                        self.skip_until = None;
                    }
                    if ch != self.in_ch || spec.rate != self.in_rate {
                        self.in_ch = ch;
                        self.center_mix = ch >= 6;
                    }
                    let planar = self.mix(&samples);
                    self.feed(planar, &mut out)?;
                    if out[0].len() >= 4096 {
                        break;
                    }
                }
                Err(SymError::DecodeError(e)) => {
                    self.errors += 1;
                    log::debug!("pacote ignorado: {e}");
                }
                Err(SymError::IoError(_)) => {
                    self.errors += 1;
                }
                Err(e) => return Err(e.into()),
            }
        }
        // compensa o atraso do reamostrador no início
        if self.delay > 0 {
            let d = self.delay.min(out[0].len());
            for o in out.iter_mut() {
                o.drain(..d);
            }
            self.delay -= d;
        }
        if out[0].is_empty() && self.done {
            return Ok(None);
        }
        Ok(Some(interleave(out)))
    }

    fn errors(&self) -> usize {
        self.errors
    }
}

fn interleave(planar: Vec<Vec<f32>>) -> Vec<f32> {
    if planar.len() == 1 {
        return planar.into_iter().next().unwrap();
    }
    let n = planar[0].len();
    let mut out = Vec::with_capacity(n * planar.len());
    for i in 0..n {
        for p in &planar {
            out.push(p[i]);
        }
    }
    out
}

fn open_sym_source(path: &str, stream_index: Option<i64>, spec: PcmSpec) -> Result<SymSource, AudioError> {
    let mut fr = open_symphonia(path)?;
    let track = match stream_index {
        Some(i) => fr.tracks().get(i as usize).cloned(),
        None => fr.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL).cloned(),
    }
    .ok_or_else(|| AudioError::new("NO_AUDIO_STREAM", "O arquivo não contém trilha de áudio decodificável."))?;
    let dec = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| AudioError::new("DECODE_FAILED", format!("Codec não suportado: {e}")))?;
    let in_rate = track.codec_params.sample_rate.unwrap_or(spec.rate);
    let in_ch = track.codec_params.channels.map(|c| c.count()).unwrap_or(1);
    let mut skip_until = None;
    if spec.start_s > 0.0 {
        let time = Time::new(spec.start_s.trunc() as u64, spec.start_s.fract());
        if let Ok(seeked) = fr.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(track.id) }) {
            skip_until = Some(seeked.required_ts);
        }
    }
    // sem FFmpeg a velocidade é por reamostragem (o tom muda): tratar a entrada como se tivesse taxa
    // in_rate·tempo encurta a saída na proporção certa (1,5× → 2/3 da duração).
    let eff_rate = ((in_rate as f64) * spec.tempo.max(0.05)).round() as usize;
    let rs = if eff_rate != spec.rate as usize {
        Some(
            rubato::FftFixedIn::<f32>::new(eff_rate, spec.rate as usize, 1024, 2, spec.channels)
                .map_err(|e| AudioError::new("DECODE_FAILED", e.to_string()))?,
        )
    } else {
        None
    };
    let delay = rs.as_ref().map(|r| r.output_delay()).unwrap_or(0);
    Ok(SymSource {
        fr,
        dec,
        track_id: track.id,
        spec,
        in_ch,
        in_rate,
        center_mix: in_ch >= 6,
        rs,
        pending: vec![Vec::new(); spec.channels],
        delay,
        done: false,
        skip_until,
        errors: 0,
    })
}

struct FfSource {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
    done: bool,
}

impl Drop for FfSource {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl PcmSource for FfSource {
    fn next_block(&mut self) -> Result<Option<Vec<f32>>> {
        if self.done {
            return Ok(None);
        }
        let mut buf = vec![0u8; 1 << 16];
        let mut got = 0;
        while got < buf.len() {
            let n = self.out.read(&mut buf[got..])?;
            if n == 0 {
                self.done = true;
                break;
            }
            got += n;
        }
        got -= got % 4;
        if got == 0 {
            return Ok(None);
        }
        Ok(Some(buf[..got].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()))
    }
}

/// Filtros de downmix, do preferido ao mais simples (5.1+: 0,6·FC + 0,2·FL + 0,2·FR).
fn downmix_filters(stream: Option<&AudioStream>) -> Vec<&'static str> {
    let plain = "aformat=channel_layouts=mono";
    if let Some(s) = stream {
        let base = s.layout.split('(').next().unwrap_or("");
        if s.channels >= 6 && ["5.1", "6.1", "7.1"].contains(&base) {
            return vec!["pan=mono|FC<3*FC+FL+FR", "pan=mono|c0<3*c2+c0+c1", "pan=1c|c0=0.6*c2+0.2*c0+0.2*c1", plain];
        }
    }
    vec![plain]
}

fn ff_args(src: &str, stream: Option<&AudioStream>, stream_index: Option<i64>, spec: PcmSpec, downmix: &str, async_fill: bool) -> Vec<String> {
    let mut a: Vec<String> = vec!["-nostdin".into(), "-hide_banner".into(), "-loglevel".into(), "error".into()];
    a.extend(["-fflags".into(), "+discardcorrupt+genpts".into(), "-err_detect".into(), "ignore_err".into()]);
    if spec.start_s > 0.0 {
        a.extend(["-ss".into(), format!("{:.3}", spec.start_s)]);
    }
    a.extend(["-i".into(), src.into()]);
    match stream_index.or(stream.map(|s| s.index)) {
        Some(i) => a.extend(["-map".into(), format!("0:{i}")]),
        None => a.extend(["-map".into(), "0:a:0".into()]),
    }
    let mut chain: Vec<String> = Vec::new();
    if async_fill {
        chain.push("aresample=async=1:min_hard_comp=0.100:first_pts=0".into());
    }
    if spec.channels == 1 {
        chain.push(downmix.into());
    }
    if (spec.tempo - 1.0).abs() > 1e-3 {
        let mut t = spec.tempo;
        while t > 2.0 {
            chain.push("atempo=2.0".into());
            t /= 2.0;
        }
        while t < 0.5 {
            chain.push("atempo=0.5".into());
            t /= 0.5;
        }
        chain.push(format!("atempo={t:.4}"));
    }
    chain.push(format!("aresample={}", spec.rate));
    a.extend(["-vn".into(), "-sn".into(), "-dn".into(), "-af".into(), chain.join(",")]);
    a.extend(["-ac".into(), spec.channels.to_string(), "-ar".into(), spec.rate.to_string()]);
    a
}

fn spawn_ff(args: &[String], out_args: &[&str]) -> std::io::Result<Child> {
    let exe = ffmpeg_path().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "ffmpeg"))?;
    no_window(Command::new(exe).args(args).args(out_args))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

fn open_ff_source(src: &str, stream: Option<&AudioStream>, stream_index: Option<i64>, spec: PcmSpec) -> Result<FfSource, AudioError> {
    let filters = downmix_filters(stream);
    let mut last_err = String::new();
    for dm in filters {
        let args = ff_args(src, stream, stream_index, spec, dm, false);
        let mut child = spawn_ff(&args, &["-f", "f32le", "pipe:1"])
            .map_err(|e| AudioError::new("FFMPEG_MISSING", format!("Biblioteca de mídia (FFmpeg) indisponível: {e}")))?;
        let mut out = BufReader::with_capacity(1 << 16, child.stdout.take().unwrap());
        // confirma que o filtro foi aceito (sem saída + processo encerrado = rejeitado)
        match out.fill_buf() {
            Ok(b) if !b.is_empty() => return Ok(FfSource { child, out, done: false }),
            _ => {
                let mut e = String::new();
                if let Some(mut se) = child.stderr.take() {
                    let _ = se.read_to_string(&mut e);
                }
                let _ = child.wait();
                last_err = e;
            }
        }
    }
    Err(AudioError::new("DECODE_FAILED", format!("Falha ao decodificar o áudio: {}", last_err.trim())))
}

/// Abre a trilha para leitura em streaming. Com o FFmpeg disponível ele é usado (mesmo
/// comportamento da versão anterior, inclusive o downmix); senão, decodificação nativa.
pub fn open_pcm(src: &str, stream: Option<&AudioStream>, stream_index: Option<i64>, spec: PcmSpec) -> Result<Box<dyn PcmSource>, AudioError> {
    let idx = stream_index.or(stream.map(|s| s.index));
    if ffmpeg_path().is_some() {
        return Ok(Box::new(open_ff_source(src, stream, idx, spec)?));
    }
    Ok(Box::new(open_sym_source(src, idx, spec)?))
}

// ---------------------------------------------------------------------------

fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    unsafe {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let w: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut free: u64 = 0;
        if GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
            return Some(free);
        }
        None
    }
    #[cfg(not(windows))]
    {
        let out = Command::new("df").arg("-Pk").arg(dir).output().ok()?;
        let s = String::from_utf8_lossy(&out.stdout);
        let line = s.lines().nth(1)?;
        line.split_whitespace().nth(3)?.parse::<u64>().ok().map(|k| k * 1024)
    }
}

/// Extrai a trilha `stream` para WAV mono 16 kHz PCM s16.
/// Retorna um aviso quando a duração extraída diverge da declarada.
pub fn extract_wav(
    src: &str,
    dst: &Path,
    stream: &AudioStream,
    duration: f64,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(f64),
    log_path: &Path,
) -> Result<Option<String>> {
    let parent = dst.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let need = (duration * SR as f64 * 2.0 * 1.05) as u64 + (64 << 20);
    if let Some(free) = free_space(parent) {
        if free < need {
            return Err(AudioError::new(
                "DISK_FULL",
                format!("Espaço insuficiente em {}: {} MB necessários, {} MB livres.", parent.display(), need >> 20, free >> 20),
            )
            .into());
        }
    }
    let tmp = dst.with_file_name(format!("{}.partial.wav", dst.file_stem().unwrap_or_default().to_string_lossy()));
    let _ = std::fs::remove_file(&tmp);
    if let Some(p) = log_path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let mut logf = std::fs::File::create(log_path)?;
    use std::io::Write;
    let _ = writeln!(logf, "extract {src} stream #{} ({}) → {} [{}]", stream.index, stream.describe(), tmp.display(), backend_version());

    let big = duration * SR as f64 * 2.0 > 3.8e9;
    let mut frames_out: u64 = 0;
    let mut errors = 0usize;
    let res: Result<()> = (|| {
        if big && ffmpeg_path().is_some() {
            // WAV > 4 GB: o FFmpeg grava RF64
            let mut last_err = String::new();
            for dm in downmix_filters(Some(stream)) {
                let args = ff_args(src, Some(stream), Some(stream.index), PcmSpec::mono(SR), dm, true);
                let tmps = tmp.to_string_lossy().to_string();
                let mut child = spawn_ff(&args, &["-c:a", "pcm_s16le", "-rf64", "auto", "-progress", "pipe:1", "-y", &tmps])?;
                let out = BufReader::new(child.stdout.take().unwrap());
                for line in out.lines().map_while(|l| l.ok()) {
                    if cancel.load(Ordering::Relaxed) {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(Cancelled.into());
                    }
                    if let Some(us) = line.strip_prefix("out_time_us=").and_then(|x| x.parse::<f64>().ok()) {
                        frames_out = (us / 1e6 * SR as f64) as u64;
                        on_progress((us / 1e6 / duration).min(1.0));
                    }
                }
                let st = child.wait()?;
                if st.success() {
                    let r = hound::WavReader::open(&tmp).map(|r| r.duration() as u64);
                    frames_out = r.unwrap_or(frames_out);
                    return Ok(());
                }
                let mut e = String::new();
                if let Some(mut se) = child.stderr.take() {
                    let _ = se.read_to_string(&mut e);
                }
                last_err = e;
            }
            return Err(AudioError::new("DECODE_FAILED", format!("Falha ao decodificar o áudio: {}", last_err.trim())).into());
        }
        let mut pcm = open_pcm(src, Some(stream), Some(stream.index), PcmSpec::mono(SR))?;
        let spec = hound::WavSpec { channels: 1, sample_rate: SR, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&tmp, spec)?;
        let mut last = Instant::now();
        let mut last_data = Instant::now();
        while let Some(block) = pcm.next_block()? {
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled.into());
            }
            if !block.is_empty() {
                last_data = Instant::now();
            } else if last_data.elapsed().as_secs() > 300 {
                return Err(AudioError::new("DECODE_STALLED", "A leitura parou de progredir por 300s (mídia/rede travada).").into());
            }
            for s in &block {
                // conversão s16 do FFmpeg: arredonda e satura
                let v = (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                w.write_sample(v)?;
            }
            frames_out += block.len() as u64;
            if duration > 0.0 && last.elapsed().as_millis() > 250 {
                last = Instant::now();
                on_progress((frames_out as f64 / SR as f64 / duration).min(1.0));
            }
        }
        errors = pcm.errors();
        w.finalize()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        let _ = writeln!(logf, "falha: {e:?}");
        if e.is::<Cancelled>() || e.is::<AudioError>() {
            return Err(e);
        }
        return Err(AudioError::new("DECODE_FAILED", format!("Falha ao decodificar o áudio: {e}")).into());
    }
    if errors > 0 {
        let _ = writeln!(logf, "{errors} pacote(s) corrompido(s) ignorado(s)");
    }
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Cancelled.into());
    }
    if frames_out == 0 {
        let _ = std::fs::remove_file(&tmp);
        return Err(AudioError::new("EMPTY_AUDIO", "A trilha de áudio não produziu amostras.").into());
    }
    let expected = stream.duration.unwrap_or(duration);
    let got = frames_out as f64 / SR as f64;
    let warning = if (got - expected).abs() > 0.5f64.max(expected * 0.005) {
        Some(format!(
            "Áudio extraído tem {got:.1}s; a trilha declara {expected:.1}s (trilha truncada ou metadados imprecisos). Detalhes em {}.",
            log_path.display()
        ))
    } else {
        None
    };
    std::fs::rename(&tmp, dst)?;
    on_progress(1.0);
    Ok(warning)
}

/// Envelope (máximo absoluto por balde) decodificando em streaming: memória O(buckets).
pub fn decode_peaks(src: &str, stream_index: Option<i64>, buckets: usize, duration: f64, cancel: Option<&AtomicBool>, rate: u32) -> Result<Vec<f32>> {
    let total = ((duration * rate as f64) as usize).max(1);
    let per = (total / buckets.max(1)).max(1);
    let mut peaks = vec![0f32; buckets.max(1)];
    let mut pos = 0usize;
    let mut pcm = open_pcm(src, None, stream_index, PcmSpec::mono(rate))?;
    while let Some(block) = pcm.next_block()? {
        if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return Err(Cancelled.into());
        }
        for x in block {
            let id = (pos / per).min(peaks.len() - 1);
            let a = x.abs();
            if a > peaks[id] {
                peaks[id] = a;
            }
            pos += 1;
        }
    }
    Ok(peaks)
}

/// Decodifica a trilha inteira para f32 mono.
pub fn decode_audio(src: &str, stream_index: Option<i64>, rate: u32) -> Result<Vec<f32>> {
    let mut pcm = open_pcm(src, None, stream_index, PcmSpec::mono(rate))?;
    let mut out = Vec::new();
    while let Some(b) = pcm.next_block()? {
        out.extend(b);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
/// Impede a suspensão automática enquanto viver.
pub struct KeepAwake {
    #[cfg(not(windows))]
    child: Option<Child>,
}

impl KeepAwake {
    pub fn new() -> Self {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            Self {}
        }
        #[cfg(not(windows))]
        {
            let pid = std::process::id().to_string();
            let child = if cfg!(target_os = "macos") {
                Command::new("caffeinate").args(["-i", "-w", &pid]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()
            } else {
                Command::new("systemd-inhibit")
                    .args(["--what=idle:sleep", "--who=WhisperDesk", "--why=Transcrição em andamento", "--mode=block", "sleep", "infinity"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok()
            };
            Self { child }
        }
    }
}

impl Default for KeepAwake {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        #[cfg(not(windows))]
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
