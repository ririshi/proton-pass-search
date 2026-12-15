//! Unlocks a locked Proton Pass session: asks for the lock code with pinentry, then gives it to
//! `pass-cli session unlock`. After a wrong code, the same prompt shows pass-cli's error and
//! asks again, until the user cancels.
//!
//! Only one prompt shows at a time; other unlocks wait for it.

use anyhow::Result;
use tokio::sync::Mutex;

use crate::pass_cli;
use crate::pinentry::Pinentry;

const TITLE: &str = "Proton Pass Search";

pub enum Outcome {
    Unlocked,
    Cancelled,
}

pub struct Unlocker {
    pinentry: String,
    prompting: Mutex<()>,
}

impl Unlocker {
    pub fn new(pinentry: String) -> Self {
        Self {
            pinentry,
            prompting: Mutex::new(()),
        }
    }

    /// `purpose` completes "Unlock Proton Pass …", such as "to load your logins for search".
    pub async fn unlock(&self, purpose: &str) -> Result<Outcome> {
        let _prompting = self.prompting.lock().await;
        let mut prompt = Pinentry::start(&self.pinentry).await?;
        prompt.set("SETTITLE", TITLE).await?;
        prompt.set("SETDESC", &description(purpose)).await?;
        prompt.set("SETPROMPT", "Lock code:").await?;
        prompt.set("SETOK", "Unlock").await?;
        loop {
            let Some(code) = prompt.get_pin().await? else {
                return Ok(Outcome::Cancelled);
            };
            match pass_cli::unlock(&code).await {
                Ok(()) => return Ok(Outcome::Unlocked),
                Err(e) => {
                    eprintln!("unlocking failed: {e:#}");
                    prompt.set("SETERROR", &format!("{e:#}")).await?;
                }
            }
        }
    }
}

fn description(purpose: &str) -> String {
    format!(
        "Unlock Proton Pass {purpose}.\n\n\
         Enter the lock code that you set with `pass-cli session create-lock`. This also \
         unlocks pass-cli in your terminals, until the session is idle for its lock timeout."
    )
}
