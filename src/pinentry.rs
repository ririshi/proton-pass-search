//! Asks for a PIN with `pinentry`, the PIN prompt of GnuPG, over its Assuan protocol.
//!
//! Each desktop has its own build: `pinentry-gnome3` shows GNOME's system prompt, and
//! `pinentry-qt` a KDE dialog. The PIN arrives on a `D` line and is wiped after use.

use std::process::Stdio;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use zeroize::Zeroizing;

/// `GPG_ERR_CANCELED`, in the low 16 bits of an `ERR` code.
const CANCELED: u32 = 99;

pub struct Pinentry {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Pinentry {
    pub async fn start(program: &str) -> Result<Self> {
        let mut child = Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting `{program}`"))?;
        let mut pinentry = Self {
            stdin: child.stdin.take().expect("stdin is piped"),
            stdout: BufReader::new(child.stdout.take().expect("stdout is piped")),
            _child: child,
        };
        pinentry
            .response()
            .await
            .with_context(|| format!("`{program}` did not greet"))?;
        Ok(pinentry)
    }

    /// Sends a `SET…` command, such as `SETTITLE` or `SETERROR`, with `text` as its argument.
    pub async fn set(&mut self, command: &str, text: &str) -> Result<()> {
        self.send(&format!("{command} {}", escape(text))).await?;
        self.response()
            .await
            .with_context(|| format!("pinentry refused {command}"))?;
        Ok(())
    }

    /// The PIN, or `None` if the user cancelled.
    pub async fn get_pin(&mut self) -> Result<Option<Zeroizing<String>>> {
        self.send("GETPIN").await?;
        match self.response().await {
            Ok(pin) => Ok(Some(pin.unwrap_or_default())),
            Err(e)
                if e.downcast_ref::<AssuanError>()
                    .is_some_and(|e| e.is_cancel()) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.context("pinentry GETPIN failed")),
        }
    }

    async fn send(&mut self, line: &str) -> Result<()> {
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;
        Ok(())
    }

    /// Reads up to `OK`, and returns the decoded data of any `D` line.
    async fn response(&mut self) -> Result<Option<Zeroizing<String>>> {
        let mut data: Option<Zeroizing<String>> = None;
        loop {
            let mut line = Zeroizing::new(String::new());
            if self.stdout.read_line(&mut line).await? == 0 {
                bail!("pinentry exited");
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line == "OK" || line.starts_with("OK ") {
                return Ok(data);
            }
            if let Some(rest) = line.strip_prefix("ERR ") {
                return Err(AssuanError::parse(rest).into());
            }
            if let Some(encoded) = line.strip_prefix("D ") {
                let decoded = unescape(encoded);
                data = Some(match data.take() {
                    Some(mut earlier) => {
                        earlier.push_str(&decoded);
                        earlier
                    }
                    None => decoded,
                });
            }
            // Status (`S`) and comment (`#`) lines carry nothing we need.
        }
    }
}

#[derive(Debug)]
struct AssuanError {
    code: u32,
    description: String,
}

impl AssuanError {
    fn parse(rest: &str) -> Self {
        let (code, description) = rest.split_once(' ').unwrap_or((rest, ""));
        Self {
            code: code.parse().unwrap_or(0),
            description: description.to_owned(),
        }
    }

    fn is_cancel(&self) -> bool {
        self.code & 0xFFFF == CANCELED
    }
}

impl std::fmt::Display for AssuanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (error {})", self.description, self.code)
    }
}

impl std::error::Error for AssuanError {}

/// Assuan arguments end at a newline, so `%`, CR and LF are sent as `%XX`.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '%' => out.push_str("%25"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            c => out.push(c),
        }
    }
    out
}

/// Decodes `%XX` escapes. A malformed escape is kept as it is.
fn unescape(text: &str) -> Zeroizing<String> {
    let bytes = text.as_bytes();
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len()));
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    Zeroizing::new(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_keeps_lines_together() {
        assert_eq!(escape("100% sure\nnext"), "100%25 sure%0Anext");
    }

    #[test]
    fn unescape_decodes_and_keeps_malformed_escapes() {
        assert_eq!(*unescape("a%25b%0Ac"), "a%b\nc");
        assert_eq!(*unescape("50%"), "50%");
        assert_eq!(*unescape("%zz"), "%zz");
        assert_eq!(*unescape("%C3%A9"), "é");
    }

    #[test]
    fn cancel_is_recognised_from_any_error_source() {
        assert!(AssuanError::parse("83886179 Operation cancelled <Pinentry>").is_cancel());
        assert!(AssuanError::parse("99").is_cancel());
        assert!(!AssuanError::parse("83886142 Timeout <Pinentry>").is_cancel());
    }
}
