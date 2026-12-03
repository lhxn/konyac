use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use std::fmt::{self, Write as _};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;

pub const MAX_OSC52_BYTES: usize = 1024 * 1024;
const SCREEN_DCS_CHUNK_BYTES: usize = 512;
const CLIPBOARD_CMD_TIMEOUT: Duration = Duration::from_millis(1500);

const OSC52_PREFIX: &str = "\x1b]52;c;";
const OSC52_SUFFIX: &str = "\x07";
const SCREEN_DCS_START: &str = "\x1bP";
const SCREEN_DCS_END: &str = "\x1b\\";

fn osc52_sequence_len(bytes: usize, screen_wrap: bool) -> Option<usize> {
    let osc_len =
        base64::encoded_len(bytes, true)?.checked_add(OSC52_PREFIX.len() + OSC52_SUFFIX.len())?;
    if screen_wrap {
        let dcs_overhead = osc_len
            .div_ceil(SCREEN_DCS_CHUNK_BYTES)
            .checked_mul(SCREEN_DCS_START.len() + SCREEN_DCS_END.len())?;
        osc_len.checked_add(dcs_overhead)
    } else {
        Some(osc_len)
    }
}

struct ScreenOsc52Writer<'a> {
    output: &'a mut String,
    chunk_used: usize,
}

impl fmt::Write for ScreenOsc52Writer<'_> {
    fn write_str(&mut self, mut ascii: &str) -> fmt::Result {
        while !ascii.is_empty() {
            if self.chunk_used == 0 {
                self.output.push_str(SCREEN_DCS_START);
            }
            let count = ascii.len().min(SCREEN_DCS_CHUNK_BYTES - self.chunk_used);
            let (head, tail) = ascii.split_at(count);
            self.output.push_str(head);
            ascii = tail;
            self.chunk_used += count;
            if self.chunk_used == SCREEN_DCS_CHUNK_BYTES {
                self.output.push_str(SCREEN_DCS_END);
                self.chunk_used = 0;
            }
        }
        Ok(())
    }
}

pub fn build_osc52_sequence(text: &str, in_tmux: bool, in_screen: bool) -> String {
    // Modern tmux intercepts native OSC 52. GNU Screen needs bounded DCS chunks.
    let screen_wrap = in_screen && !in_tmux;
    let len = osc52_sequence_len(text.len(), screen_wrap).expect("OSC 52 length overflow");
    encode_osc52(text, screen_wrap, len)
}

fn encode_osc52(text: &str, screen_wrap: bool, len: usize) -> String {
    let mut output = String::with_capacity(len);
    let encoded = Base64Display::new(text.as_bytes(), &STANDARD);
    let sequence = format_args!("{OSC52_PREFIX}{encoded}{OSC52_SUFFIX}");
    if screen_wrap {
        let mut screen = ScreenOsc52Writer {
            output: &mut output,
            chunk_used: 0,
        };
        screen
            .write_fmt(sequence)
            .expect("writing OSC 52 to a String");
        if screen.chunk_used != 0 {
            output.push_str(SCREEN_DCS_END);
        }
    } else {
        output
            .write_fmt(sequence)
            .expect("writing OSC 52 to a String");
    }
    output
}

pub fn write_osc52(writer: &mut impl Write, text: &str) -> Result<(), String> {
    let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    let in_screen = std::env::var_os("STY").is_some_and(|v| !v.is_empty());
    let screen_wrap = in_screen && !in_tmux;
    let len = osc52_sequence_len(text.len(), screen_wrap)
        .filter(|&len| len <= MAX_OSC52_BYTES)
        .ok_or_else(|| {
            format!(
                "Encoded OSC 52 sequence exceeds {} MiB limit",
                MAX_OSC52_BYTES / (1024 * 1024)
            )
        })?;
    let seq = encode_osc52(text, screen_wrap, len);
    writer
        .write_all(seq.as_bytes())
        .and_then(|()| writer.flush())
        .map_err(|e| format!("Failed writing OSC 52 sequence to TTY: {e}"))
}

pub async fn write_via_command(cmd: &[String], text: &str) -> Result<(), String> {
    let Some(program) = cmd.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return Err("copy_cmd cannot be empty".into());
    };
    let mut child = Command::new(program)
        .args(&cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Failed to spawn '{program}': {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| format!("Missing stdin pipe for '{program}'"))?;

    let op = async {
        stdin
            .write_all(text.as_bytes())
            .await
            .map_err(|e| format!("Failed writing to '{program}' stdin: {e}"))?;
        stdin
            .shutdown()
            .await
            .map_err(|e| format!("Failed closing '{program}' stdin: {e}"))?;
        drop(stdin);
        child
            .wait()
            .await
            .map_err(|e| format!("'{program}' wait failed: {e}"))
    };

    let status = match tokio::time::timeout(CLIPBOARD_CMD_TIMEOUT, op).await {
        Ok(res) => res?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(format!("'{program}' timed out"));
        }
    };

    if status.success() {
        Ok(())
    } else {
        Err(format!("'{program}' exited with status {status}"))
    }
}

pub fn write_output_file(path: &Path, text: &str) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "Refusing to write output file '{}' through symlink",
            path.display()
        ));
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("output");
    let tmp_name = format!(".{file_name}.konyac-tmp-{}", Uuid::now_v7());
    let tmp_path = path.with_file_name(tmp_name);

    let mut tmp = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|e| format!("Failed creating temp file '{}': {e}", tmp_path.display()))?;

    if let Err(err) = tmp
        .write_all(text.as_bytes())
        .and_then(|()| tmp.flush())
        .and_then(|()| std::fs::rename(&tmp_path, path))
    {
        drop(tmp);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed to write output file '{}': {err}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn osc52_encodes_plain_tmux_and_chunked_screen_sequences() {
        assert_eq!(
            build_osc52_sequence("hello", false, false),
            "\x1b]52;c;aGVsbG8=\x07"
        );
        // tmux receives native OSC 52 rather than DCS passthrough
        assert_eq!(
            build_osc52_sequence("hello", true, false),
            "\x1b]52;c;aGVsbG8=\x07"
        );
        assert_eq!(
            build_osc52_sequence("hello", false, true),
            "\x1bP\x1b]52;c;aGVsbG8=\x07\x1b\\"
        );

        // Large payload in GNU Screen splits into bounded <=512-byte DCS chunks
        let long = "a".repeat(1200);
        let screen_seq = build_osc52_sequence(&long, false, true);
        let chunks: Vec<&str> = screen_seq
            .split("\x1b\\")
            .filter(|s| !s.is_empty())
            .collect();
        assert!(chunks.len() > 2);
        for chunk in chunks {
            assert!(chunk.starts_with("\x1bP"));
            assert!(chunk.len() <= SCREEN_DCS_CHUNK_BYTES + 2);
        }
    }

    #[test]
    fn osc52_rejects_oversized_encoded_payload() {
        // Raw bytes below 1 MiB whose base64 OSC sequence exceeds MAX_OSC52_BYTES
        let big = "a".repeat(800 * 1024);
        let mut sink = Vec::new();
        let err = write_osc52(&mut sink, &big).unwrap_err();
        assert!(err.contains("OSC 52"));
        assert!(sink.is_empty());
    }

    #[test]
    fn osc52_size_accounts_for_padding_and_screen_chunk_boundaries() {
        for bytes in [0, 1, 2, 3, 375, 378, 379, 380, 381, 1200] {
            let text = "x".repeat(bytes);
            let raw = build_osc52_sequence(&text, false, false);
            let screen = build_osc52_sequence(&text, false, true);
            assert_eq!(osc52_sequence_len(bytes, false), Some(raw.len()));
            assert_eq!(osc52_sequence_len(bytes, true), Some(screen.len()));
            assert_eq!(
                screen
                    .replace(SCREEN_DCS_START, "")
                    .replace(SCREEN_DCS_END, ""),
                raw
            );
            assert_eq!(build_osc52_sequence(&text, true, true), raw);
        }
        let max_raw = (MAX_OSC52_BYTES - OSC52_PREFIX.len() - OSC52_SUFFIX.len()) / 4 * 3;
        assert_eq!(osc52_sequence_len(max_raw, false), Some(MAX_OSC52_BYTES));
        assert!(osc52_sequence_len(max_raw + 1, false).unwrap() > MAX_OSC52_BYTES);
        assert!(osc52_sequence_len(max_raw, true).unwrap() > MAX_OSC52_BYTES);
        assert_eq!(osc52_sequence_len(usize::MAX, true), None);
    }

    #[tokio::test]
    async fn write_via_command_pipes_utf8_and_handles_missing_binary() {
        let dir = TempDir::new().unwrap();
        let out_path = dir.path().join("copied.txt");
        let cmd = vec![
            "sh".to_string(),
            "-c".to_string(),
            format!("cat > \"{}\"", out_path.display()),
        ];
        write_via_command(&cmd, "你好 world").await.unwrap();
        assert_eq!(std::fs::read_to_string(&out_path).unwrap(), "你好 world");

        let missing = vec!["konyac-nonexistent-clipboard-cmd-xyz".to_string()];
        let err = write_via_command(&missing, "abc").await.unwrap_err();
        assert!(err.contains("Failed to spawn"));
    }

    #[test]
    fn write_output_file_writes_atomically_and_rejects_symlinks() {
        let dir = TempDir::new().unwrap();
        let out_path = dir.path().join("out.txt");
        write_output_file(&out_path, "first").unwrap();
        write_output_file(&out_path, "译文").unwrap();
        assert_eq!(std::fs::read_to_string(&out_path).unwrap(), "译文");

        let link_path = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&out_path, &link_path).unwrap();
        let err = write_output_file(&link_path, "overwrite").unwrap_err();
        assert!(err.contains("symlink"));
        assert_eq!(std::fs::read_to_string(&out_path).unwrap(), "译文");

        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 2);
    }
}
