//! What happens when the user picks a result: copy one field of the item, reload the list, or
//! lock the session, then notify.
//!
//! If the session is locked, a pick asks for the lock code first. Each unlock reloads the list,
//! and so does a pick when the list is older than the refresh age. Nothing else calls
//! Proton, so an idle session locks on time.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use zbus::Connection;

use crate::clipboard::{self, Backend, Content};
use crate::index::{Entry, Index};
use crate::notify;
use crate::pass_cli;
use crate::unlock::{Outcome, Unlocker};

const LOAD_PURPOSE: &str = "to load your logins for search";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Password,
    /// The username, or the email when the item has no username.
    Username,
    /// The current one-time code.
    Totp,
}

impl Field {
    pub fn describe(self) -> &'static str {
        match self {
            Field::Password => "password",
            Field::Username => "username",
            Field::Totp => "one-time code",
        }
    }

    /// Whether `entry` has this field, judged from the listing.
    pub fn available(self, entry: &Entry) -> bool {
        match self {
            Field::Password => true,
            Field::Username => !entry.account.is_empty(),
            Field::Totp => entry.login.has_totp,
        }
    }
}

#[derive(Clone, Copy)]
pub struct CopySettings {
    pub backend: Backend,
    pub clear_after: Duration,
}

pub struct Actions {
    pub index: Arc<Index>,
    copy: CopySettings,
    refresh_after: Duration,
    unlocker: Unlocker,
}

impl Actions {
    pub fn new(
        index: Arc<Index>,
        copy: CopySettings,
        refresh_after: Duration,
        unlocker: Unlocker,
    ) -> Self {
        Self {
            index,
            copy,
            refresh_after,
            unlocker,
        }
    }

    /// Copies `field` of `entry` in the background and reports the outcome as a notification.
    pub fn copy_and_notify(self: &Arc<Self>, conn: &Connection, entry: &Entry, field: Field) {
        let this = self.clone();
        let conn = conn.clone();
        let title = entry.login.title.clone();
        let purpose = format!(
            "to copy the {} of \u{201c}{title}\u{201d} ({})",
            field.describe(),
            entry.subtext()
        );
        let share_id = entry.login.share_id.clone();
        let item_id = entry.login.item_id.clone();
        let account = entry.account.clone();
        tokio::spawn(async move {
            let attempt = || copy(this.copy, &share_id, &item_id, &account, field);
            let copied = match attempt().await {
                Err(e) if pass_cli::is_locked(&e) => match this.unlocker.unlock(&purpose).await {
                    Ok(Outcome::Unlocked) => {
                        this.spawn_refresh();
                        attempt().await.map(Some)
                    }
                    Ok(Outcome::Cancelled) => Ok(None),
                    Err(e) => Err(e),
                },
                other => other.map(Some),
            };
            let (icon, summary, body) = match copied {
                Ok(Some(what)) => ("dialog-password", format!("Copied {what}"), title),
                Ok(None) => return,
                Err(e) => (
                    "dialog-error",
                    format!("Could not copy from {title}"),
                    format!("{e:#}"),
                ),
            };
            notify::send(&conn, icon, &summary, &body).await;
            this.index.refresh_if_older_than(this.refresh_after);
        });
    }

    /// Reloads the list in the background, after an unlock if the session is locked, and
    /// reports the outcome as a notification.
    pub fn reload_and_notify(self: &Arc<Self>, conn: &Connection) {
        let this = self.clone();
        let conn = conn.clone();
        tokio::spawn(async move {
            this.index.refresh().await;
            let mut snapshot = this.index.snapshot();
            if snapshot.locked {
                match this.unlocker.unlock(LOAD_PURPOSE).await {
                    Ok(Outcome::Unlocked) => {
                        this.index.refresh().await;
                        snapshot = this.index.snapshot();
                    }
                    Ok(Outcome::Cancelled) => return,
                    Err(e) => {
                        let body = format!("{e:#}");
                        notify::send(&conn, "dialog-error", "Could not unlock", &body).await;
                        return;
                    }
                }
            }
            let (icon, summary, body) = match &snapshot.error {
                None => (
                    "dialog-password",
                    format!("Loaded {} logins", snapshot.entries.len()),
                    "Search again to see them.".to_owned(),
                ),
                Some(error) => (
                    "dialog-error",
                    "Could not load logins".to_owned(),
                    error.clone(),
                ),
            };
            notify::send(&conn, icon, &summary, &body).await;
        });
    }

    /// Locks the session now and reports the outcome as a notification. The list stays in
    /// memory, so searches still work; the next copy asks for the lock code.
    pub fn lock_and_notify(&self, conn: &Connection) {
        let conn = conn.clone();
        tokio::spawn(async move {
            let (icon, summary, body) = match pass_cli::lock().await {
                Ok(()) => (
                    "dialog-password",
                    "Locked Proton Pass",
                    "The next copy asks for the session lock code.".to_owned(),
                ),
                Err(e) => (
                    "dialog-error",
                    "Could not lock Proton Pass",
                    format!("{e:#}"),
                ),
            };
            notify::send(&conn, icon, summary, &body).await;
        });
    }

    fn spawn_refresh(&self) {
        let index = self.index.clone();
        tokio::spawn(async move { index.refresh().await });
    }
}

/// Returns what was copied, for the notification.
async fn copy(
    settings: CopySettings,
    share_id: &str,
    item_id: &str,
    account: &str,
    field: Field,
) -> Result<String> {
    let secret = Content::Secret {
        clear_after: settings.clear_after,
    };
    let clears = format!("clears in {} s", settings.clear_after.as_secs());
    match field {
        Field::Password => {
            let password = pass_cli::password(share_id, item_id).await?;
            if password.is_empty() {
                bail!("the item has no password");
            }
            clipboard::copy(settings.backend, &password, secret).await?;
            Ok(format!("password ({clears})"))
        }
        Field::Username => {
            if account.is_empty() {
                bail!("the item has no username or email");
            }
            clipboard::copy(settings.backend, account, Content::Plain).await?;
            Ok("username".to_owned())
        }
        Field::Totp => {
            let code = pass_cli::totp(share_id, item_id).await?;
            clipboard::copy(settings.backend, &code, secret).await?;
            Ok(format!("one-time code ({clears})"))
        }
    }
}
