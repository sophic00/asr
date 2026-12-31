use std::io::{self, Write};
use std::process::{Command, Stdio};

pub struct SavedClipboard {
    mime: String,
    data: Vec<u8>,
}

const PREFERRED_MIMES: &[&str] = &[
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "image/png",
    "image/jpeg",
    "image/webp",
];

pub fn save() -> Option<SavedClipboard> {
    let list = Command::new("wl-paste")
        .arg("--list-types")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !list.status.success() {
        return None;
    }

    let types_str = String::from_utf8_lossy(&list.stdout);
    let types: Vec<&str> = types_str.lines().map(str::trim).filter(|s| !s.is_empty()).collect();
    if types.is_empty() {
        return None;
    }

    let mime = PREFERRED_MIMES
        .iter()
        .copied()
        .find(|cand| types.contains(cand))
        .unwrap_or(types[0])
        .to_string();

    let out = Command::new("wl-paste")
        .args(["--no-newline", "--type", &mime])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }

    Some(SavedClipboard {
        mime,
        data: out.stdout,
    })
}

pub fn copy_text(text: &str) -> io::Result<()> {
    copy_bytes("text/plain;charset=utf-8", text.as_bytes())
}

pub fn restore(saved: Option<SavedClipboard>) -> io::Result<()> {
    match saved {
        Some(s) => copy_bytes(&s.mime, &s.data),
        None => {
            let status = Command::new("wl-copy")
                .arg("--clear")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("wl-copy --clear exited with {status}")))
            }
        }
    }
}

fn copy_bytes(mime: &str, data: &[u8]) -> io::Result<()> {
    let mut child = Command::new("wl-copy")
        .args(["--type", mime, "--"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(data)?;
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("wl-copy exited with {status}")))
    }
}
