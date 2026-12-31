# tinyasr-dictate

Lightweight toggle-to-dictate daemon for **KDE Plasma Wayland** powered by
[TinyASR](https://github.com/dkaraush/tinyasr) (`en-ru-uk.tzf`, Silero VAD, and
optional `tinypar` paragraphing).

## How it works

```text
Global shortcut (Ctrl+Space) ──► tinyasr-dictate daemon ──► pw-record (16 kHz mono)
                                         │
2nd press (Ctrl+Space) ──────────────────┴─► TinyASR full-context pass
                                               └─► filler removal (+ optional LLM cleanup)
                                                     └─► wl-copy + RemoteDesktop Ctrl+Shift+V
                                                           └─► restore previous clipboard
```

- **Global shortcut:** `org.freedesktop.portal.GlobalShortcuts` (single `CTRL+space` toggle by default; optional `toggle_llm` / `cancel`).
- **Auto-paste:** `org.freedesktop.portal.RemoteDesktop` (keyboard only, `persist_mode = 2` so KDE remembers permission via a `restore_token`). No `ydotool` or `/dev/uinput` setup required.
- **Tray icon:** Native `StatusNotifierItem` (`ksni`), shown only while recording (red mic badge) or transcribing/cleaning up (amber dots) by default (`tray_mode = "when_active"`). Left-click toggles; right-click offers Stop/Start, Cancel, and Quit.
- **Audio:** PipeWire `pw-record` (mono 16 kHz `f32le`).
- **LLM cleanup + local fallback:** Any OpenAI-compatible `/chat/completions` endpoint (OpenRouter, local Ollama / `llama-server`, etc.) via `curl` (`--connect-timeout 3`). When `llm.enabled = true`, raw TinyASR text goes straight to the LLM first; if offline, missing an API key, rate-limited, or timed out, it automatically falls back to local rule-based filler removal (`um`, `uh`, `er`, `ah`, `hmm`, etc.).

## Quick start

1. Download the English model files (~36 MiB compressed, ~40 MiB unzipped into `~/.local/share/tinyasr-dictate/models/`):

   ```bash
   ./scripts/download-models.sh
   ```

2. Build and install:

   ```bash
   cargo build --release
   install -Dm755 target/release/tinyasr-dictate ~/.local/bin/tinyasr-dictate
   ```

3. Run the daemon:

   ```bash
   tinyasr-dictate daemon
   ```

   On first start, KDE Plasma may ask to approve the `Ctrl+Space` and `Ctrl+Shift+Space` global shortcuts. On the first paste, KDE may ask once to allow keyboard input via the RemoteDesktop portal; that permission is persisted in `~/.local/share/tinyasr-dictate/state.json`.

4. Optional autostart with `systemd --user`:

   ```bash
   install -Dm644 scripts/tinyasr-dictate.service ~/.config/systemd/user/tinyasr-dictate.service
   systemctl --user daemon-reload
   systemctl --user enable --now tinyasr-dictate.service
   ```

## CLI commands

| Command | Action |
|---|---|
| `tinyasr-dictate daemon` | Run background daemon |
| `tinyasr-dictate toggle` | Start or stop dictation (same as `Ctrl+Space`) |
| `tinyasr-dictate toggle-llm` | Start or stop dictation with LLM cleanup forced on (same as `Ctrl+Shift+Space`) |
| `tinyasr-dictate cancel` | Cancel active recording without pasting |
| `tinyasr-dictate status` | Print daemon status |
| `tinyasr-dictate quit` | Stop running daemon |
| `tinyasr-dictate transcribe <file>` | Offline-transcribe any audio file via `ffmpeg` |
| `tinyasr-dictate config-path` | Print config file path |

## Configuration

Created automatically on first run at `~/.config/tinyasr-dictate/config.toml`:

- `paste_method`: `"ctrl_shift_v"` (default, matches Handy), `"ctrl_v"`, or `"none"` (clipboard only).
- `clipboard_handling`: `"preserve"` (save & restore previous clipboard, image-safe) or `"keep"`.
- `tray_mode`: `"when_active"` (default — appears only while recording/processing), `"always"`, or `"off"`.
- `filler_word_removal`: `true` (strips standalone `um`, `uh`, `er`, `ah`, `hmm`).
- `context_phrases`: optional list of custom words/jargon to bias TinyASR toward.
- `shortcuts`: `toggle = "CTRL+space"`, `toggle_llm = ""`, `cancel = ""`.

### LLM correction settings

Edit the `[llm]` section of `~/.config/tinyasr-dictate/config.toml`. With `enabled = true`, `Ctrl+Space` sends raw TinyASR output to the LLM first and falls back to local filler removal if offline, missing a key, rate-limited, or timed out.

**Local (Ollama):**

```toml
[llm]
enabled = false
base_url = "http://localhost:11434/v1"
model = "qwen3:0.6b"
```

**Local (`llama-server` / llama.cpp):**

```toml
[llm]
enabled = false
base_url = "http://127.0.0.1:8080/v1"
model = "local"
```

**Cloud (e.g., OpenRouter free tier):**

```toml
[llm]
enabled = false
base_url = "https://openrouter.ai/api/v1"
model = "nvidia/nemotron-3.5-lightning:free"
api_key_env = "OPENROUTER_API_KEY"
disable_reasoning = true
```

## Layout

- `vendor/tinyasr/` — vendored source of `dkaraush/tinyasr` (`c2e03f26`, Apache 2.0, zero external dependencies, no model blobs).
- `src/` — daemon, PipeWire capture, portal client, clipboard, tray, filler removal, and optional LLM client.
- `scripts/download-models.sh` — fetches `en-ru-uk.tzf.gz`, `silero_vad.onnx.gz`, and `tinypar.tpar.gz`.
- `scripts/tinyasr-dictate.service` — optional `systemd --user` unit.
