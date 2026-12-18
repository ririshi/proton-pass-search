# proton-pass-search

Search your Proton Pass logins from KDE's KRunner, or from the GNOME Shell overview, and copy a
password, username or one-time code without opening the Proton Pass app.

The KRunner version works. The GNOME version is a work in progress: it passes the same tests,
but nobody has run it on a real GNOME session yet.

## Requirements

- **`pass-cli`:** Proton's command-line client, [logged in](https://protonpass.github.io/pass-cli/)
  with a normal session (`pass-cli login`). Access-token and agent sessions cannot list
  usernames and URLs.
- **Rust:** to build.
- **KDE:** Plasma 6.
- **GNOME:** `wl-clipboard` (`wl-copy`), because GNOME's compositor lacks the clipboard
  protocol this tool uses on KDE.
- **`pinentry`:** only for a session with a lock (see [Session lock](#session-lock)). Use the
  build for your desktop: `pinentry-gnome3` or `pinentry-qt`.

## Install

```sh
./install.sh            # KRunner
./install.sh --gnome    # KRunner files plus the GNOME search provider
./install.sh --uninstall
```

The script installs `~/.local/bin/proton-pass-search`, a D-Bus service file and the KRunner
plugin file, all without root. GNOME reads search providers only from system directories, so
for GNOME the script prints one `sudo install` command for you to run.

## Use

### KRunner

- **Search:** press Alt+Space and type `pp ` followed by part of a name, username or URL.
- **Search only Proton Pass:** bind a shortcut to
  `qdbus6 org.kde.krunner /App displaySingleRunner proton-pass-search`. In that mode the `pp`
  prefix is optional.
- **Copy:** Enter copies the password. The buttons on a result copy the username (👤) or the
  current one-time code (⏱); the ⏱ button appears only on items that have one.

### GNOME

GNOME results have no buttons, so a word after `pp` picks what to copy:

| Type | Copies |
|---|---|
| `pp github` | password |
| `pp u github` | username, or the email if the item has no username |
| `pp t github` | one-time code |

The prefix alone (`pp`) shows **Reload Proton Pass logins**, which loads the list again, and
**Lock Proton Pass** (see [Session lock](#session-lock)).

### Session lock

A lock makes Proton refuse the session after it has been idle for a while, until you enter a
lock code, like the PIN of the Proton Pass browser extension. Set one up once:

```sh
pass-cli session create-lock --idle-timeout 300   # 30 to 900 seconds
```

Then:

- **Searching** never needs the code: the list of titles, usernames and URLs stays in memory.
- **Copying** from a locked session asks for the code first, with `pinentry`. The prompt names
  the item and the field. After a wrong code, it shows the error and asks again; cancel to stop.
- **Before the first load,** for example after you log in, every `pp` search shows
  **Proton Pass is locked**. Enter asks for the code and loads the list; then search again.
- **Locking now:** **Lock Proton Pass** runs `pass-cli session lock`. The list stays in memory,
  so searches still work; the next copy asks for the code.
- **Unlocking here** also unlocks `pass-cli` in your terminals, because both use one session.

### What you see after copying

A notification names the item and what was copied, never the secret. Passwords and one-time
codes are cleared from the clipboard after 30 seconds, unless you have copied something else
since. On KDE, Klipper then puts back its latest history entry.

## How it works

One process serves both desktops over D-Bus: the KRunner interface at `/krunner` and the GNOME
search-provider interface at `/gnome`, under the name `local.ProtonPassSearch`. The desktop
starts it on the first search.

- **Loading:** at start-up, the service lists every vault with `pass-cli` in parallel. That took
  2–4 s for 473 logins in 14 vaults. Searches after that take milliseconds.
- **Reloading:** after each unlock, after a copy if the list is 5 minutes old, and on
  **Reload Proton Pass logins**. Searches never call `pass-cli`, because every call to Proton
  restarts a session lock's idle timer.
- **Search:** ranks the way Proton Pass's own search does. Every word must occur in the title,
  username, email or a URL. A title match always beats any other match, and an exact match
  beats a prefix, which beats the start of a word, which beats any other substring. Case and
  accents are ignored.
- **Copying:** fetches the secret with `pass-cli` only when you pick a result.
- **Unlocking:** `pass-cli session unlock` reads the lock code only from a terminal. The
  service runs it on a pseudo-terminal of its own and types the code there.

### Security properties

- **No secrets in memory between copies:** the list keeps titles, usernames, emails, URLs and
  whether an item has a one-time code. Passwords in `pass-cli`'s output are skipped while
  parsing, and output buffers are wiped after use.
- **Nothing on disk:** the service writes no files.
- **No shell:** `pass-cli` runs with an argument list.
- **Lock code:** goes from `pinentry` to the pseudo-terminal of `pass-cli session unlock`, never
  onto a command line, into the environment or into a log, and is wiped after use.
- **Kept out of clipboard history:** secrets are offered with `x-kde-passwordManagerHint:
  secret`, which Klipper honours. Through `wl-copy` (GNOME), that needs wl-clipboard 2.3.0 or
  later; with an older one, such as 2.2.1 in Ubuntu, secrets are copied without the hint.
- **One side effect on Proton Business accounts:** listing with `--show-secrets` marks every
  listed item as read in the organisation's audit data. See `TODO.md`.

### Options

```text
--clear-after <SECONDS>    clear copied secrets after this long [default: 30]
--refresh-after <SECONDS>  reload the list after the next copy once it is this old [default: 300]
--clipboard <BACKEND>      auto | data-control | wl-copy [default: auto]
--pinentry <PROGRAM>       asks for the lock code of a locked session [default: pinentry]
```

To change them, edit the `Exec=` line in
`~/.local/share/dbus-1/services/local.ProtonPassSearch.service`.

## Tests

```sh
cargo test
```

The integration tests start everything they need and stop it afterwards, so they never touch
your desktop:

- **D-Bus:** a private `dbus-daemon` for each test.
- **Clipboard:** a headless `kwin_wayland --virtual` for tests that copy.
- **`pass-cli`:** a fake one (`tests/fixtures/bin/pass-cli`) serving `tests/fixtures/data`. It
  can simulate a session lock, and reads the lock code from its controlling terminal.
- **`pinentry`:** a fake one (`tests/fixtures/bin/pinentry`) that answers with set codes.
- **Notifications:** a fake notification server that records what the service sends.

They need `dbus-daemon`, `kwin_wayland` and `wl-clipboard`. Clipboard tests run once for each
clipboard backend.
