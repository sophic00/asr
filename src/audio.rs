use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

pub const SAMPLE_RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = 1_600; // 100 ms of mono 16 kHz audio

/// Clamp incoming PCM samples to TinyASR's required `[-1.0, 1.0]` range;
/// resampling overshoots slightly above 1.0 can otherwise silence output.
#[inline]
pub fn sanitize_sample(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

pub struct Recorder {
    child: Child,
    reader: Option<JoinHandle<io::Result<()>>>,
}

impl Recorder {
    /// Start capturing mono 16 kHz f32le PCM from PipeWire via `pw-record`.
    pub fn start(
        target: &str,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> io::Result<Self> {
        let mut cmd = Command::new("pw-record");
        cmd.args([
            "--raw",
            "--rate",
            "16000",
            "--channels",
            "1",
            "--format",
            "f32",
            "--latency",
            "50ms",
        ]);
        if !target.trim().is_empty() {
            cmd.args(["--target", target.trim()]);
        }
        cmd.arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("failed to start pw-record (is PipeWire running?): {e}"),
            )
        })?;

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("pw-record stdout missing"))?;

        let reader = thread::Builder::new()
            .name("tinyasr-audio".into())
            .spawn(move || {
                let mut byte_buf = [0u8; CHUNK_SAMPLES * 4];
                let mut carry = [0u8; 4];
                let mut carry_len = 0usize;
                let mut samples = Vec::with_capacity(CHUNK_SAMPLES);

                loop {
                    let n = match stdout.read(&mut byte_buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    };

                    let mut offset = 0usize;
                    if carry_len > 0 {
                        let need = 4 - carry_len;
                        let take = need.min(n);
                        carry[carry_len..carry_len + take].copy_from_slice(&byte_buf[..take]);
                        carry_len += take;
                        offset = take;
                        if carry_len == 4 {
                            samples.push(sanitize_sample(f32::from_le_bytes(carry)));
                            carry_len = 0;
                        }
                    }

                    let rem = n - offset;
                    let full_bytes = (rem / 4) * 4;
                    for chunk in byte_buf[offset..offset + full_bytes].chunks_exact(4) {
                        let b = [chunk[0], chunk[1], chunk[2], chunk[3]];
                        samples.push(sanitize_sample(f32::from_le_bytes(b)));
                        if samples.len() >= CHUNK_SAMPLES {
                            if tx.send(std::mem::take(&mut samples)).is_err() {
                                return Ok(());
                            }
                            samples.reserve(CHUNK_SAMPLES);
                        }
                    }

                    let tail = rem - full_bytes;
                    if tail > 0 {
                        let start = offset + full_bytes;
                        carry[..tail].copy_from_slice(&byte_buf[start..n]);
                        carry_len = tail;
                    }
                }

                if !samples.is_empty() {
                    let _ = tx.send(samples);
                }
                Ok(())
            })?;

        Ok(Self {
            child,
            reader: Some(reader),
        })
    }

    /// Gracefully stop `pw-record` (SIGTERM so PipeWire flushes buffered audio)
    /// and wait for the reader thread to finish draining stdout.
    pub fn stop(mut self) {
        let pid = self.child.id();
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        let _ = self.child.wait();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_sample;

    #[test]
    fn clamps_overshoots_and_non_finite() {
        assert_eq!(sanitize_sample(1.05), 1.0);
        assert_eq!(sanitize_sample(-1.2), -1.0);
        assert_eq!(sanitize_sample(0.25), 0.25);
        assert_eq!(sanitize_sample(f32::NAN), 0.0);
        assert_eq!(sanitize_sample(f32::INFINITY), 0.0);
    }
}
