use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tinyasr::{Models, Transcription};

use crate::audio::Recorder;
use crate::clipboard;
use crate::config::{ClipboardHandling, Config, PasteMethod, socket_path};
use crate::llm;
use crate::portal::{RemotePaste, notify, spawn_global_shortcuts};
use crate::text;
use crate::tray::{TrayController, TrayState};

#[derive(Debug, Clone, Copy)]
pub enum Cmd {
    Toggle,
    ToggleLlm,
    Cancel,
    Status,
    Quit,
}

struct ActiveRecording {
    use_llm: bool,
    started_at: Instant,
    recorder: Recorder,
    cancel_flag: Arc<AtomicBool>,
    worker: JoinHandle<String>,
}

enum DaemonState {
    Idle,
    Recording(ActiveRecording),
}

pub fn run() -> Result<(), String> {
    let cfg = Config::load_or_create()?;
    let asr_path = cfg.asr_path();
    let vad_path = cfg.vad_path();
    if !asr_path.exists() || !vad_path.exists() {
        return Err(format!(
            "model files missing in {} (run scripts/download-models.sh)",
            cfg.model_dir.display()
        ));
    }

    let t0 = Instant::now();
    let mut models = Models::load_file(&asr_path, &vad_path)
        .map_err(|e| format!("failed to load TinyASR models: {e}"))?;
    if cfg.use_tinypar {
        let para_path = cfg.para_path();
        if para_path.exists() {
            models
                .set_para_file(Some(&para_path))
                .map_err(|e| format!("failed to load tinypar: {e}"))?;
        }
    }
    models.set_threads(cfg.threads.max(1));
    let models = Arc::new(models);
    eprintln!(
        "loaded TinyASR models (lang={}, threads={}, beam={}) in {:.0} ms",
        cfg.language,
        cfg.threads.max(1),
        cfg.beam.max(1),
        t0.elapsed().as_secs_f64() * 1000.0
    );

    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (status_req_tx, status_req_rx) = mpsc::channel::<mpsc::Sender<String>>();
    let _sock_guard = start_ipc_server(cmd_tx.clone(), status_req_tx)?;

    spawn_global_shortcuts(cfg.shortcuts.clone(), cmd_tx.clone());

    let mut tray = TrayController::new(cfg.tray_mode, cmd_tx.clone());
    let mut paste = RemotePaste::new();
    let mut state = DaemonState::Idle;

    eprintln!("tinyasr-dictate daemon ready (socket: {})", socket_path().display());

    loop {
        while let Ok(reply_tx) = status_req_rx.try_recv() {
            let label = match &state {
                DaemonState::Idle => "idle".to_string(),
                DaemonState::Recording(r) => format!(
                    "recording ({:.1}s, llm={})",
                    r.started_at.elapsed().as_secs_f64(),
                    r.use_llm
                ),
            };
            let _ = reply_tx.send(label);
        }

        let cmd = match cmd_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        match cmd {
            Cmd::Status => {
                // Status queries are answered over IPC via `status_req_rx`.
            }
            Cmd::Quit => {
                if let DaemonState::Recording(rec) = std::mem::replace(&mut state, DaemonState::Idle)
                {
                    rec.cancel_flag.store(true, Ordering::Relaxed);
                    rec.recorder.stop();
                    let _ = rec.worker.join();
                }
                tray.set_state(TrayState::Idle);
                break;
            }
            Cmd::Cancel => {
                if let DaemonState::Recording(rec) = std::mem::replace(&mut state, DaemonState::Idle)
                {
                    rec.cancel_flag.store(true, Ordering::Relaxed);
                    rec.recorder.stop();
                    let _ = rec.worker.join();
                    tray.set_state(TrayState::Idle);
                    eprintln!("dictation cancelled");
                    if cfg.notify {
                        notify("Dictation cancelled", "");
                    }
                }
            }
            Cmd::Toggle => {
                handle_toggle(
                    &mut state,
                    &cfg,
                    &models,
                    &mut tray,
                    &mut paste,
                    cfg.llm.enabled,
                );
            }
            Cmd::ToggleLlm => {
                handle_toggle(&mut state, &cfg, &models, &mut tray, &mut paste, true);
            }
        }
    }

    Ok(())
}

fn handle_toggle(
    state: &mut DaemonState,
    cfg: &Config,
    models: &Arc<Models>,
    tray: &mut TrayController,
    paste: &mut RemotePaste,
    use_llm: bool,
) {
    match std::mem::replace(state, DaemonState::Idle) {
        DaemonState::Idle => {
            let (audio_tx, audio_rx) = mpsc::channel::<Vec<f32>>();
            let recorder = match Recorder::start(&cfg.mic_target, audio_tx) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("audio error: {e}");
                    notify("Dictation failed", &e.to_string());
                    return;
                }
            };

            let cancel_flag = Arc::new(AtomicBool::new(false));
            let cancel_worker = Arc::clone(&cancel_flag);
            let models_worker = Arc::clone(models);
            let lang = cfg.language.clone();
            let beam = cfg.beam.max(1);
            let context_phrases = cfg.context_phrases.clone();
            let context_score = cfg.context_score;

            let worker = thread::Builder::new()
                .name("tinyasr-infer".into())
                .spawn(move || {
                    let mut tr = match Transcription::new(&models_worker, &lang, beam) {
                        Ok(t) => t,
                        Err(e) => {
                            eprintln!("tinyasr init error: {e}");
                            return String::new();
                        }
                    };
                    if !context_phrases.is_empty() {
                        let refs: Vec<&str> =
                            context_phrases.iter().map(String::as_str).collect();
                        tr.set_context_phrases(&refs, context_score);
                    }

                    let mut all_words = Vec::new();
                    while let Ok(chunk) = audio_rx.recv() {
                        if cancel_worker.load(Ordering::Relaxed) {
                            return String::new();
                        }
                        tr.push(&chunk);
                        for piece in tr.by_ref() {
                            all_words.extend(piece);
                        }
                    }

                    if cancel_worker.load(Ordering::Relaxed) {
                        return String::new();
                    }
                    tr.finish();
                    for piece in tr {
                        all_words.extend(piece);
                    }
                    text::join_words(&all_words)
                })
                .expect("spawn inference thread");

            tray.set_state(TrayState::Recording);
            eprintln!("recording started (llm={use_llm})");
            *state = DaemonState::Recording(ActiveRecording {
                use_llm,
                started_at: Instant::now(),
                recorder,
                cancel_flag,
                worker,
            });
        }
        DaemonState::Recording(rec) => {
            let audio_secs = rec.started_at.elapsed().as_secs_f64();
            tray.set_state(TrayState::Processing);
            let stop_t0 = Instant::now();
            rec.recorder.stop();
            let raw_text = rec.worker.join().unwrap_or_default();
            let asr_ms = stop_t0.elapsed().as_secs_f64() * 1000.0;

            let raw_trimmed = raw_text.trim();
            let mut final_text = finalize_text(cfg, rec.use_llm, raw_trimmed);

            if cfg.append_trailing_space && !final_text.is_empty() {
                final_text.push(' ');
            }

            eprintln!(
                "transcribed {:.1}s audio (stop-to-text {:.0} ms): {:?}",
                audio_secs, asr_ms, final_text
            );

            if !final_text.is_empty() {
                deliver_text(cfg, paste, &final_text);
            } else if cfg.notify {
                notify("No speech detected", "");
            }

            tray.set_state(TrayState::Idle);
        }
    }
}

fn local_fallback(cfg: &Config, raw: &str) -> String {
    if cfg.filler_word_removal {
        text::remove_fillers(raw, &cfg.extra_filler_words)
    } else {
        raw.to_string()
    }
}

fn finalize_text(cfg: &Config, use_llm: bool, raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if !use_llm {
        return local_fallback(cfg, raw);
    }

    let llm_t0 = Instant::now();
    match llm::post_process(&cfg.llm, raw) {
        Ok(cleaned) if !cleaned.is_empty() => {
            eprintln!(
                "llm cleanup finished in {:.0} ms",
                llm_t0.elapsed().as_secs_f64() * 1000.0
            );
            cleaned
        }
        Ok(_) => {
            eprintln!("llm returned empty output; falling back to local filler removal");
            local_fallback(cfg, raw)
        }
        Err(e) => {
            eprintln!("llm unavailable ({e}); falling back to local filler removal");
            if cfg.notify {
                notify("LLM unavailable — used local fallback", &e);
            }
            local_fallback(cfg, raw)
        }
    }
}

fn deliver_text(cfg: &Config, paste: &mut RemotePaste, text: &str) {
    if cfg.paste_method == PasteMethod::None {
        if let Err(e) = clipboard::copy_text(text) {
            eprintln!("clipboard error: {e}");
            notify("Copy failed", &e.to_string());
        } else {
            notify("Copied to clipboard", text);
        }
        return;
    }

    let saved = if cfg.clipboard_handling == ClipboardHandling::Preserve {
        clipboard::save()
    } else {
        None
    };

    if let Err(e) = clipboard::copy_text(text) {
        eprintln!("clipboard error: {e}");
        notify("Copy failed", &e.to_string());
        return;
    }

    thread::sleep(Duration::from_millis(cfg.paste_delay_ms));
    match paste.send_paste(cfg.paste_method) {
        Ok(()) => {
            if cfg.clipboard_handling == ClipboardHandling::Preserve {
                thread::sleep(Duration::from_millis(cfg.paste_restore_delay_ms));
                if let Err(e) = clipboard::restore(saved) {
                    eprintln!("clipboard restore error: {e}");
                }
            }
        }
        Err(e) => {
            eprintln!("paste failed (left text on clipboard): {e}");
            notify("Text copied (auto-paste unavailable)", &e);
        }
    }
}

struct SocketGuard(std::path::PathBuf);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn start_ipc_server(
    cmd_tx: mpsc::Sender<Cmd>,
    status_req_tx: mpsc::Sender<mpsc::Sender<String>>,
) -> Result<SocketGuard, String> {
    let path = socket_path();
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            return Err(format!("another daemon is already running at {}", path.display()));
        }
        let _ = fs::remove_file(&path);
    }

    let listener = UnixListener::bind(&path)
        .map_err(|e| format!("bind socket {}: {e}", path.display()))?;

    thread::Builder::new()
        .name("tinyasr-ipc".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let reply = match line.trim() {
                    "toggle" => {
                        let _ = cmd_tx.send(Cmd::Toggle);
                        "ok\n".to_string()
                    }
                    "toggle-llm" => {
                        let _ = cmd_tx.send(Cmd::ToggleLlm);
                        "ok\n".to_string()
                    }
                    "cancel" => {
                        let _ = cmd_tx.send(Cmd::Cancel);
                        "ok\n".to_string()
                    }
                    "quit" => {
                        let _ = cmd_tx.send(Cmd::Quit);
                        "ok\n".to_string()
                    }
                    "status" => {
                        let (tx, rx) = mpsc::channel();
                        if status_req_tx.send(tx).is_ok() {
                            let _ = cmd_tx.send(Cmd::Status);
                            rx.recv_timeout(Duration::from_secs(1))
                                .map(|s| format!("{s}\n"))
                                .unwrap_or_else(|_| "unknown\n".to_string())
                        } else {
                            "stopped\n".to_string()
                        }
                    }
                    other => format!("error: unknown command '{other}'\n"),
                };
                let mut w = &stream;
                let _ = w.write_all(reply.as_bytes());
            }
        })
        .map_err(|e| format!("spawn ipc thread: {e}"))?;

    Ok(SocketGuard(path))
}

pub fn send_command(cmd: &str) -> Result<String, String> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path).map_err(|e| {
        format!(
            "cannot connect to daemon at {} ({e}); start it with `tinyasr-dictate daemon`",
            path.display()
        )
    })?;
    stream
        .write_all(format!("{cmd}\n").as_bytes())
        .map_err(|e| format!("write command: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .map_err(|e| format!("read reply: {e}"))?;
    Ok(reply.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::finalize_text;
    use crate::config::Config;

    #[test]
    fn falls_back_to_filler_removal_when_key_missing() {
        let mut cfg = Config::default();
        cfg.llm.enabled = true;
        cfg.llm.base_url = "https://openrouter.ai/api/v1".into();
        cfg.llm.model = "nvidia/nemotron-3.5-lightning:free".into();
        cfg.llm.api_key = String::new();
        cfg.llm.api_key_env = "TINYASR_NONEXISTENT_KEY_VAR".into();

        assert_eq!(
            finalize_text(&cfg, true, "Um, I think, uh, we should ship it."),
            "I think we should ship it."
        );
    }

    #[test]
    fn falls_back_to_filler_removal_when_endpoint_unreachable() {
        let mut cfg = Config::default();
        cfg.llm.enabled = true;
        cfg.llm.base_url = "http://127.0.0.1:1/v1".into();
        cfg.llm.model = "local".into();
        cfg.llm.timeout_secs = 2;

        assert_eq!(
            finalize_text(&cfg, true, "Uh yeah, hmm, looks good."),
            "Yeah looks good."
        );
    }
}
