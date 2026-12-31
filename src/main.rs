mod audio;
mod clipboard;
mod config;
mod daemon;
mod llm;
mod portal;
mod text;
mod tray;

use std::process::{Command, Stdio};
use std::time::Instant;

use tinyasr::{Models, Transcription};

use crate::config::Config;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");

    let res = match cmd {
        "daemon" => daemon::run(),
        "toggle" | "toggle-llm" | "cancel" | "status" | "quit" => {
            daemon::send_command(cmd).map(|reply| println!("{reply}"))
        }
        "transcribe" => {
            let Some(path) = args.get(1) else {
                eprintln!("usage: tinyasr-dictate transcribe <audio-file>");
                std::process::exit(2);
            };
            transcribe_file(path)
        }
        "config-path" => {
            println!("{}", config::config_dir().join("config.toml").display());
            Ok(())
        }
        "help" | "-h" | "--help" => {
            print_help();
            Ok(())
        }
        other => Err(format!("unknown command: {other}\n\nrun with --help for usage")),
    };

    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn transcribe_file(path: &str) -> Result<(), String> {
    let cfg = Config::load_or_create()?;
    let load_t0 = Instant::now();
    let mut models = Models::load_file(cfg.asr_path(), cfg.vad_path())
        .map_err(|e| format!("load models: {e}"))?;
    if cfg.use_tinypar && cfg.para_path().exists() {
        models
            .set_para_file(Some(&cfg.para_path()))
            .map_err(|e| format!("load tinypar: {e}"))?;
    }
    models.set_threads(cfg.threads.max(1));
    let load_ms = load_t0.elapsed().as_secs_f64() * 1000.0;

    let out = Command::new("ffmpeg")
        .args([
            "-v", "error", "-i", path, "-f", "f32le", "-acodec", "pcm_f32le", "-ac", "1", "-ar",
            "16000", "-",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("run ffmpeg: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let samples: Vec<f32> = out
        .stdout
        .chunks_exact(4)
        .map(|b| audio::sanitize_sample(f32::from_le_bytes([b[0], b[1], b[2], b[3]])))
        .collect();
    let dur_s = samples.len() as f64 / audio::SAMPLE_RATE as f64;

    let t0 = Instant::now();
    let mut tr = Transcription::new(&models, &cfg.language, cfg.beam.max(1))
        .map_err(|e| format!("Transcription::new: {e}"))?;
    tr.push(&samples);
    tr.finish();
    let mut words = Vec::new();
    for piece in tr {
        words.extend(piece);
    }
    let infer_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let raw = text::join_words(&words);
    let cleaned = if cfg.filler_word_removal {
        text::remove_fillers(&raw, &cfg.extra_filler_words)
    } else {
        raw
    };
    println!("{cleaned}");
    let rtfx = if infer_ms > 0.0 {
        dur_s / (infer_ms / 1000.0)
    } else {
        0.0
    };
    eprintln!(
        "load: {load_ms:.0} ms | audio: {dur_s:.2} s | infer: {infer_ms:.0} ms ({rtfx:.1}x realtime)"
    );
    Ok(())
}

fn print_help() {
    println!(
        "\
tinyasr-dictate — lightweight Wayland speech-to-text daemon (TinyASR)

USAGE:
  tinyasr-dictate daemon              Run background daemon (tray + global shortcuts + IPC)
  tinyasr-dictate toggle              Start or stop dictation and paste at cursor
  tinyasr-dictate toggle-llm          Same, forcing LLM post-processing on
  tinyasr-dictate cancel              Cancel active recording without pasting
  tinyasr-dictate status              Print daemon state
  tinyasr-dictate quit                Stop the running daemon
  tinyasr-dictate transcribe <file>   Offline-transcribe an audio file (benchmark/test)
  tinyasr-dictate config-path         Print config file location"
    );
}
