//! Calls Proton's `pass-cli` and parses its JSON output.
//!
//! Commands run with an argument list, never through a shell. Output buffers are wiped when
//! dropped, and listings keep no passwords or TOTP secrets: the parser skips those fields.
//!
//! A session with a lock (`pass-cli session create-lock`) refuses every call once it has been
//! idle for its lock timeout. Such a call fails with [`Locked`], and [`unlock`] lifts the lock.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

const PASS_CLI: &str = "pass-cli";
/// The name of Proton's API error 300008, which `pass-cli` prints for a locked session.
const SESSION_LOCKED: &str = "SessionLocked";
/// Part of the prompt of `pass-cli session unlock`: "Enter lock code: ".
const UNLOCK_PROMPT: &str = "lock code";
/// How long `pass-cli session unlock` may take, including its calls to Proton.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// A call failed because the session is locked.
#[derive(Debug)]
pub struct Locked;

impl std::fmt::Display for Locked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the Proton Pass session is locked")
    }
}

impl std::error::Error for Locked {}

pub fn is_locked(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.is::<Locked>())
}

pub struct Vault {
    pub name: String,
    pub share_id: String,
}

/// A login item, without its password or TOTP secret.
pub struct Login {
    pub share_id: String,
    pub item_id: String,
    pub title: String,
    pub username: String,
    pub email: String,
    pub urls: Vec<String>,
    pub has_totp: bool,
}

pub async fn vaults() -> Result<Vec<Vault>> {
    parse_vaults(&run(&["vault", "list", "--output", "json"]).await?)
}

fn parse_vaults(json: &[u8]) -> Result<Vec<Vault>> {
    #[derive(Deserialize)]
    struct VaultList {
        vaults: Vec<VaultJson>,
    }
    #[derive(Deserialize)]
    struct VaultJson {
        name: String,
        share_id: String,
    }

    let list: VaultList =
        serde_json::from_slice(json).context("parsing `pass-cli vault list` output")?;
    Ok(list
        .vaults
        .into_iter()
        .map(|v| Vault {
            name: v.name,
            share_id: v.share_id,
        })
        .collect())
}

/// Lists the active login items in one vault.
///
/// Usernames, emails and URLs appear only with `--show-secrets`, which also prints passwords.
pub async fn logins(share_id: &str) -> Result<Vec<Login>> {
    let out = run(&[
        "item",
        "list",
        "--share-id",
        share_id,
        "--filter-state",
        "active",
        "--filter-type",
        "login",
        "--output",
        "json",
        "--show-secrets",
    ])
    .await?;
    parse_logins(&out)
}

/// Keeps active login items; other types and trashed items are dropped.
fn parse_logins(json: &[u8]) -> Result<Vec<Login>> {
    #[derive(Deserialize)]
    struct ItemList {
        items: Vec<ItemJson>,
    }
    #[derive(Deserialize)]
    struct ItemJson {
        id: String,
        share_id: String,
        state: String,
        content: ContentJson,
    }
    #[derive(Deserialize)]
    struct ContentJson {
        title: String,
        content: KindJson,
    }
    /// The item type is the single key of this object, such as `Login` or `Note`.
    #[derive(Deserialize)]
    struct KindJson {
        #[serde(rename = "Login")]
        login: Option<LoginJson>,
    }
    #[derive(Deserialize)]
    struct LoginJson {
        username: String,
        email: String,
        urls: Vec<String>,
        #[serde(rename = "totp_uri", deserialize_with = "is_non_empty_secret")]
        has_totp: bool,
    }

    let list: ItemList =
        serde_json::from_slice(json).context("parsing `pass-cli item list` output")?;
    Ok(list
        .items
        .into_iter()
        .filter(|item| item.state == "Active")
        .filter_map(|item| {
            let login = item.content.content.login?;
            Some(Login {
                share_id: item.share_id,
                item_id: item.id,
                title: item.content.title,
                username: login.username,
                email: login.email,
                urls: login.urls,
                has_totp: login.has_totp,
            })
        })
        .collect())
}

pub async fn password(share_id: &str, item_id: &str) -> Result<Zeroizing<String>> {
    let uri = format!("pass://{share_id}/{item_id}/password");
    parse_field(&run_item(&["item", "view", &uri]).await?)
}

/// `pass-cli item view` ends its output with a newline that is not part of the field.
fn parse_field(out: &[u8]) -> Result<Zeroizing<String>> {
    let text = std::str::from_utf8(out).context("`pass-cli item view` printed invalid UTF-8")?;
    Ok(Zeroizing::new(
        text.strip_suffix('\n').unwrap_or(text).to_owned(),
    ))
}

/// The current one-time code of an item.
pub async fn totp(share_id: &str, item_id: &str) -> Result<Zeroizing<String>> {
    let uri = format!("pass://{share_id}/{item_id}");
    parse_totp(&run_item(&["item", "totp", &uri, "--output", "json"]).await?)
}

fn parse_totp(json: &[u8]) -> Result<Zeroizing<String>> {
    #[derive(Deserialize)]
    struct TotpJson {
        #[serde(deserialize_with = "zeroizing_string")]
        totp: Zeroizing<String>,
    }

    let parsed: TotpJson =
        serde_json::from_slice(json).context("parsing `pass-cli item totp` output")?;
    Ok(parsed.totp)
}

/// Runs a lookup of one item by its ids. On a locked session, `pass-cli` 2.8.1 fails that lookup
/// with only "422 Unprocessable Entity", so after a failure `vault list`, which names the lock,
/// tells whether the session is locked.
async fn run_item(args: &[&str]) -> Result<Zeroizing<Vec<u8>>> {
    let error = match run(args).await {
        Ok(out) => return Ok(out),
        Err(e) if is_locked(&e) => return Err(e),
        Err(e) => e,
    };
    match run(&["vault", "list", "--output", "json"]).await {
        Err(e) if is_locked(&e) => Err(e),
        _ => Err(error),
    }
}

async fn run(args: &[&str]) -> Result<Zeroizing<Vec<u8>>> {
    let out = Command::new(PASS_CLI)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("starting `{PASS_CLI}`"))?;
    let stdout = Zeroizing::new(out.stdout);
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains(SESSION_LOCKED) {
            return Err(Locked.into());
        }
        bail!(
            "`{PASS_CLI} {} {}` failed: {}",
            args[0],
            args[1],
            stderr.trim()
        );
    }
    Ok(stdout)
}

/// Locks the session now. It needs a lock from `pass-cli session create-lock`; a session that is
/// already locked stays locked, and the call succeeds.
pub async fn lock() -> Result<()> {
    run(&["session", "lock"]).await.map(drop)
}

/// Unlocks the session with its lock code.
///
/// `pass-cli session unlock` reads the code from its controlling terminal only. So it runs in a
/// new session on a pseudo-terminal, and the code goes to that terminal after the prompt shows.
pub async fn unlock(code: &str) -> Result<()> {
    tokio::time::timeout(UNLOCK_TIMEOUT, unlock_on_pty(code))
        .await
        .map_err(|_| anyhow::anyhow!("`{PASS_CLI} session unlock` timed out"))?
}

async fn unlock_on_pty(code: &str) -> Result<()> {
    let (master, slave) = open_pty().context("opening a pseudo-terminal")?;
    let slave_fd = slave.as_raw_fd();
    let mut command = Command::new(PASS_CLI);
    // As its stdin, the child holds the terminal from `exec` on. Without a holder, a read from
    // `master` fails with EIO, as if the child had exited.
    command
        .args(["session", "unlock"])
        .stdin(Stdio::from(slave))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: the closure calls only async-signal-safe functions.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 || libc::ioctl(slave_fd, libc::TIOCSCTTY, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("starting `{PASS_CLI}`"))?;
    // The command held the parent's copy of the slave; with it gone, reads from `master` end
    // when the child exits.
    drop(command);
    let stdout = read_all(child.stdout.take().expect("stdout is piped"));
    let stderr = read_all(child.stderr.take().expect("stderr is piped"));

    let mut terminal = tokio::fs::File::from_std(std::fs::File::from(master));
    if wait_for_prompt(&mut terminal).await {
        let line = Zeroizing::new(format!("{code}\n"));
        terminal
            .write_all(line.as_bytes())
            .await
            .context("writing the lock code")?;
        terminal.flush().await.context("writing the lock code")?;
    }

    let status = child.wait().await.context("waiting for `pass-cli`")?;
    let stdout = stdout.await.context("reading `pass-cli` output")??;
    let stderr = stderr.await.context("reading `pass-cli` output")??;
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        bail!("`{PASS_CLI} session unlock` failed: {}", stderr.trim());
    }
    // A session that is not locked needs no code and is not an error.
    eprintln!(
        "{PASS_CLI} session unlock: {}",
        String::from_utf8_lossy(&stdout).trim()
    );
    Ok(())
}

/// A pseudo-terminal: (master, slave). Neither end survives into a child's `exec`.
fn open_pty() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: on success, openpty hands over two new descriptors that nothing else owns.
    let fds = unsafe {
        let opened = libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        );
        if opened == -1 {
            return Err(std::io::Error::last_os_error());
        }
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    };
    for fd in [&fds.0, &fds.1] {
        // SAFETY: `fd` is open and owned by this function.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(fds)
}

/// Reads the terminal until the unlock prompt shows. False if the child exits without one.
async fn wait_for_prompt(terminal: &mut tokio::fs::File) -> bool {
    let mut seen = Vec::new();
    let mut chunk = [0; 256];
    loop {
        // A read of a master whose slave has closed fails with EIO.
        match terminal.read(&mut chunk).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => seen.extend_from_slice(&chunk[..n]),
        }
        if String::from_utf8_lossy(&seen).contains(UNLOCK_PROMPT) {
            return true;
        }
    }
}

fn read_all(mut from: impl AsyncRead + Unpin + Send + 'static) -> JoinHandle<Result<Vec<u8>>> {
    tokio::spawn(async move {
        let mut buf = Vec::new();
        from.read_to_end(&mut buf).await?;
        Ok(buf)
    })
}

fn zeroizing_string<'de, D: Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(d).map(Zeroizing::new)
}

fn is_non_empty_secret<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    zeroizing_string(d).map(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERSONAL: &[u8] = include_bytes!("../tests/fixtures/data/items-share-personal.json");

    #[test]
    fn vaults_parse() {
        let vaults = parse_vaults(include_bytes!("../tests/fixtures/data/vaults.json")).unwrap();
        let names: Vec<_> = vaults
            .iter()
            .map(|v| (v.name.as_str(), v.share_id.as_str()))
            .collect();
        assert_eq!(
            names,
            [("Personal", "share-personal"), ("Work", "share-work")]
        );
    }

    #[test]
    fn logins_keep_active_logins_only() {
        let logins = parse_logins(PERSONAL).unwrap();
        let titles: Vec<_> = logins.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(titles, ["GitHub", "Bänk"]);
    }

    #[test]
    fn logins_carry_fields_but_no_secrets() {
        let logins = parse_logins(PERSONAL).unwrap();
        let github = &logins[0];
        assert_eq!(
            (github.share_id.as_str(), github.item_id.as_str()),
            ("share-personal", "item-github")
        );
        assert_eq!(github.username, "alice");
        assert_eq!(github.email, "alice@example.com");
        assert_eq!(github.urls, ["https://github.com/login"]);
        assert!(github.has_totp);
        assert!(!logins[1].has_totp);
    }

    #[test]
    fn logins_reject_unexpected_shape() {
        assert!(parse_logins(br#"{"items": [{"id": 1}]}"#).is_err());
    }

    #[test]
    fn field_drops_one_trailing_newline() {
        assert_eq!(*parse_field(b"secret\n").unwrap(), "secret");
        assert_eq!(*parse_field(b"secret").unwrap(), "secret");
        assert_eq!(
            *parse_field(b"ends with newline\n\n").unwrap(),
            "ends with newline\n"
        );
    }

    #[test]
    fn totp_parses() {
        let json = include_bytes!("../tests/fixtures/data/totp-item-github.json");
        assert_eq!(*parse_totp(json).unwrap(), "123456");
    }
}
