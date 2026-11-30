//! Verificação da leitura de mídia num diretório de amostras (ignorado; rodar à mão):
//!   $env:MB_DIR="...\media"; cargo test --release --bin WhisperDesk media_bench -- --ignored --nocapture
//! Para simular um PC sem FFmpeg, rode com um PATH que não o contenha.
//!
//! Para cada arquivo: probe, reprodução inteira (48 kHz estéreo), reprodução a partir do meio, 1,5× e
//! a extração mono de 16 kHz usada pela transcrição. Mede a duração obtida contra a do probe.

use std::time::Instant;

use super::media::{self, PcmSpec};

fn play(path: &str, idx: Option<i64>, spec: PcmSpec) -> Result<(f64, f64, usize, f64), String> {
    let t = Instant::now();
    let mut src = media::open_pcm(path, None, idx, spec).map_err(|e| format!("{} {}", e.code, e.message))?;
    let mut n = 0usize;
    let mut sq = 0f64;
    while let Some(b) = src.next_block().map_err(|e| format!("{e:#}"))? {
        n += b.len();
        sq += b.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>();
    }
    let secs = n as f64 / spec.channels as f64 / spec.rate as f64;
    Ok((secs, t.elapsed().as_secs_f64(), src.errors(), (sq / n.max(1) as f64).sqrt()))
}

#[test]
#[ignore]
fn media_bench() {
    let dir = std::env::var("MB_DIR").expect("MB_DIR");
    println!("ffmpeg: {:?} · ffprobe: {:?}", media::ffmpeg_path(), media::ffprobe_path());
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    for p in files {
        let path = p.to_string_lossy().to_string();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let info = match media::probe(&path) {
            Ok(i) => i,
            Err(e) => {
                println!("{name:<28} PROBE FALHOU: {}", format!("{} {}", e.code, e.message));
                continue;
            }
        };
        let st = info.default_stream();
        let d = info.duration;
        let idx = Some(st.index);
        let stereo = |start_s: f64, tempo: f64| PcmSpec { rate: 48_000, channels: 2, start_s, tempo };
        let show = |r: Result<(f64, f64, usize, f64), String>, want: f64| match r {
            Ok((s, t, e, rms)) => format!("{s:6.2}s/{want:6.2} em {t:4.2}s rms {rms:.4}{}", if e > 0 { format!(" ({e} erros)") } else { String::new() }),
            Err(e) => format!("ERRO {e}"),
        };
        println!(
            "{name:<28} {:>6} {}ch {:>5}Hz dur {d:6.2}\n    tocar  {}\n    meio   {}\n    1,5x   {}\n    16k    {}",
            st.codec,
            st.channels,
            st.sample_rate,
            show(play(&path, idx, stereo(0.0, 1.0)), d),
            show(play(&path, idx, stereo(d / 2.0, 1.0)), d / 2.0),
            show(play(&path, idx, stereo(0.0, 1.5)), d / 1.5),
            show(play(&path, idx, PcmSpec::mono(16_000)), d),
        );
    }
}
