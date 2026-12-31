use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::Deserialize;
use serde_json::json;

use crate::config::LlmConfig;

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: Option<String>,
}

struct TempFile(PathBuf);

impl TempFile {
    fn create_private(name: &str, contents: &[u8]) -> Result<Self, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Use temp_dir() rather than XDG_RUNTIME_DIR: curl 8.24 on this host
        // cannot open files under /run/user/<uid> (exit 26).
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "tinyasr-dictate-{name}-{}-{n}.tmp",
            std::process::id()
        ));
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("create temp file: {e}"))?;
        f.write_all(contents)
            .map_err(|e| format!("write temp file: {e}"))?;
        Ok(Self(path))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Call an OpenAI-compatible `/chat/completions` endpoint using `curl`
/// (supports local Ollama / llama-server over HTTP and cloud APIs over HTTPS
/// without compiling a TLS stack into this binary).
pub fn post_process(cfg: &LlmConfig, transcript: &str) -> Result<String, String> {
    if transcript.trim().is_empty() {
        return Ok(String::new());
    }
    if cfg.model.trim().is_empty() {
        return Err("llm.model is empty in config.toml".into());
    }

    let base = cfg.base_url.trim_end_matches('/');
    let url = format!("{base}/chat/completions");
    let user_prompt = cfg.prompt.replace("${output}", transcript);

    let mut body = json!({
        "model": cfg.model,
        "temperature": cfg.temperature,
        "messages": [
            { "role": "user", "content": user_prompt }
        ]
    });
    if cfg.disable_reasoning {
        body["reasoning"] = json!({ "enabled": false });
    }
    let api_key = resolve_api_key(cfg);
    if api_key.is_empty() && !is_local_url(&url) {
        return Err("no API key configured for remote LLM endpoint".into());
    }
    let body_bytes = serde_json::to_vec(&body).map_err(|e| format!("serialize llm body: {e}"))?;
    let body_file = TempFile::create_private("llm-body", &body_bytes)?;

    let mut cfg_lines = String::from("header = \"Content-Type: application/json\"\n");
    if !api_key.is_empty() {
        let escaped = api_key.replace('\\', "\\\\").replace('"', "\\\"");
        cfg_lines.push_str(&format!("header = \"Authorization: Bearer {escaped}\"\n"));
    }
    let header_file = TempFile::create_private("llm-hdr", cfg_lines.as_bytes())?;

    let timeout = cfg.timeout_secs.max(1).to_string();
    let output = Command::new("curl")
        .args([
            "-fsS",
            "--connect-timeout",
            "3",
            "--max-time",
            &timeout,
            "--config",
            header_file.0.to_str().ok_or("non-utf8 runtime dir")?,
            "--data-binary",
            &format!("@{}", body_file.0.to_str().ok_or("non-utf8 runtime dir")?),
            &url,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("spawn curl: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("curl failed ({}): {}", output.status, stderr.trim()));
    }

    let parsed: ChatResponse = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("parse llm response: {e}"))?;
    let content = parsed
        .choices
        .into_iter()
        .next()
        .and_then(|c| c.message.content)
        .ok_or_else(|| "llm returned empty content".to_string())?;

    Ok(strip_think_tags(&content).trim().to_string())
}

fn resolve_api_key(cfg: &LlmConfig) -> String {
    if !cfg.api_key_env.trim().is_empty() {
        if let Ok(val) = std::env::var(cfg.api_key_env.trim()) {
            if !val.trim().is_empty() {
                return val.trim().to_string();
            }
        }
    }
    cfg.api_key.trim().to_string()
}

fn is_local_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let host_port = rest.split('/').next().unwrap_or(rest);
    let host = if let Some(h) = host_port.strip_prefix('[') {
        h.split(']').next().unwrap_or(h)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// Some small reasoning models (e.g. Qwen3) emit `<think>...</think>` blocks.
fn strip_think_tags(s: &str) -> &str {
    if let Some(end) = s.rfind("</think>") {
        &s[end + "</think>".len()..]
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::{is_local_url, strip_think_tags};

    #[test]
    fn strips_qwen_think_prefix() {
        assert_eq!(strip_think_tags("<think>hmm</think>\nHello world.").trim(), "Hello world.");
        assert_eq!(strip_think_tags("Plain answer."), "Plain answer.");
    }

    #[test]
    fn detects_local_urls() {
        assert!(is_local_url("http://localhost:11434/v1/chat/completions"));
        assert!(is_local_url("http://127.0.0.1:8080/v1/chat/completions"));
        assert!(is_local_url("http://[::1]:8080/v1/chat/completions"));
        assert!(!is_local_url("https://openrouter.ai/api/v1/chat/completions"));
        assert!(!is_local_url("https://localhost.example.com/v1/chat/completions"));
    }
}
