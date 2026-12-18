//! A session with a lock, end to end against the fake `pass-cli` and `pinentry`.
//!
//! The fake `pass-cli session unlock` reads the lock code from its controlling terminal, so
//! these tests also cover the pseudo-terminal that the service gives it.

mod common;

use std::collections::HashMap;
use std::time::Duration;

use common::{Options, RemoteMatch, Session};
use zbus::OwnedVariant;

const CODE: &str = "4821";
const GITHUB: &str = "share-personal/item-github";
const SSO: &str = "share-work/item-sso";

fn ids(matches: &[RemoteMatch]) -> Vec<&str> {
    matches.iter().map(|m| m.0.as_str()).collect()
}

fn meta(m: &HashMap<String, OwnedVariant>, key: &str) -> String {
    String::try_from(m[key].try_clone().unwrap()).unwrap()
}

async fn locked_session() -> Session {
    Session::start(Options {
        lock_code: Some(CODE),
        ..Options::default()
    })
    .await
}

/// The commands of the fake pinentry that start with `prefix`.
fn pinentry(s: &Session, prefix: &str) -> Vec<String> {
    s.pinentry_log()
        .into_iter()
        .filter(|line| line.starts_with(prefix))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn locked_start_offers_an_unlock_that_loads_the_list() {
    let s = locked_session().await;
    let matches = s.krunner_match("pp github").await;
    assert_eq!(ids(&matches), ["unlock"]);
    assert_eq!(matches[0].1, "Proton Pass is locked");

    s.set_pins(&[CODE]);
    s.krunner_run("unlock", "").await;
    assert_eq!(s.next_notification().await.summary, "Loaded 3 logins");
    assert!(!s.is_locked());
    assert_eq!(ids(&s.krunner_match("pp github").await), [GITHUB, SSO]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_prompt_says_what_it_unlocks_and_why() {
    let s = locked_session().await;
    s.krunner_match("pp github").await;
    s.set_pins(&[CODE]);
    s.krunner_run("unlock", "").await;
    s.next_notification().await;
    assert_eq!(pinentry(&s, "SETTITLE"), ["SETTITLE Proton Pass Search"]);
    let desc = pinentry(&s, "SETDESC").concat();
    assert!(
        desc.starts_with("SETDESC Unlock Proton Pass to load your logins for search.%0A%0A"),
        "{desc}"
    );
    assert!(
        desc.contains("also unlocks pass-cli in your terminals"),
        "{desc}"
    );
    assert_eq!(
        pinentry(&s, "SETPROMPT"),
        ["SETPROMPT Enter your lock code"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lock_code_goes_only_through_the_terminal() {
    let s = locked_session().await;
    s.krunner_match("pp github").await;
    s.set_pins(&[CODE]);
    s.krunner_run("unlock", "").await;
    s.next_notification().await;
    let calls = s.pass_cli_calls();
    assert!(calls.contains(&"session unlock".to_owned()), "{calls:?}");
    assert!(calls.iter().all(|c| !c.contains(CODE)), "{calls:?}");
    assert!(!s.service_log().contains(CODE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_code_shows_the_error_and_asks_again() {
    let s = locked_session().await;
    s.krunner_match("pp github").await;
    s.set_pins(&["0000", CODE]);
    s.krunner_run("unlock", "").await;
    assert_eq!(s.next_notification().await.summary, "Loaded 3 logins");
    assert_eq!(pinentry(&s, "GETPIN").len(), 2);
    let errors = pinentry(&s, "SETERROR");
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("WrongLockCode"), "{errors:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_keeps_the_lock_and_says_nothing() {
    let s = locked_session().await;
    s.krunner_match("pp github").await;
    s.set_pins(&[]);
    s.krunner_run("unlock", "").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(pinentry(&s, "GETPIN").len(), 1);
    assert_eq!(s.notification_count(), 0);
    assert!(s.is_locked());
    assert_eq!(ids(&s.krunner_match("pp github").await), ["unlock"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_on_a_locked_session_names_the_item_then_tries_again() {
    let s = Session::start(Options::default()).await;
    s.krunner_match("pp github").await;
    std::fs::write(s.data.join("locked"), CODE).unwrap();
    s.set_pins(&[CODE]);

    // Without Wayland the clipboard fails, after the password has been fetched.
    s.krunner_run(GITHUB, "").await;
    let n = s.next_notification().await;
    assert_eq!(n.summary, "Could not copy from GitHub");
    let desc = pinentry(&s, "SETDESC").concat();
    assert!(
        desc.starts_with(
            "SETDESC Unlock Proton Pass to copy the password of \u{201c}GitHub\u{201d} \
             (alice · github.com · Personal)."
        ),
        "{desc}"
    );
    let views = s
        .pass_cli_calls()
        .iter()
        .filter(|c| c.starts_with("item view"))
        .count();
    assert_eq!(views, 2, "one refused while locked, one after the unlock");
    // The first load, the check that the failed view was a lock, and the reload after the unlock.
    s.eventually(Duration::from_secs(5), || {
        let lists = s
            .pass_cli_calls()
            .iter()
            .filter(|c| c.starts_with("vault list"))
            .count();
        (lists == 3).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_copy_on_an_open_session_asks_for_no_code() {
    let s = Session::start(Options::default()).await;
    s.krunner_match("pp github").await;
    let error = "Error: Invalid status code: 422 Unprocessable Entity";
    std::fs::write(s.data.join("fail-view"), error).unwrap();

    s.krunner_run(GITHUB, "").await;
    let n = s.next_notification().await;
    assert_eq!(n.summary, "Could not copy from GitHub");
    assert!(n.body.contains(error), "{}", n.body);
    assert!(s.pinentry_log().is_empty(), "{:?}", s.pinentry_log());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lock_result_locks_and_keeps_the_list() {
    let s = Session::start(Options::default()).await;
    s.krunner_match("pp github").await;
    s.create_lock(CODE);

    s.krunner_run("lock", "").await;
    let n = s.next_notification().await;
    assert_eq!(
        (n.summary.as_str(), n.body.as_str()),
        (
            "Locked Proton Pass",
            "The next copy asks for the session lock code."
        )
    );
    assert!(s.is_locked());
    assert_eq!(ids(&s.krunner_match("pp github").await), [GITHUB, SSO]);

    // Locking again is no error.
    s.krunner_run("lock", "").await;
    assert_eq!(s.next_notification().await.summary, "Locked Proton Pass");

    s.set_pins(&[CODE]);
    s.krunner_run(GITHUB, "").await;
    s.next_notification().await;
    assert_eq!(pinentry(&s, "GETPIN").len(), 1);
    assert!(!s.is_locked());
}

#[tokio::test(flavor = "multi_thread")]
async fn locking_without_a_lock_shows_the_error() {
    let s = Session::start(Options::default()).await;
    s.krunner_run("lock", "").await;
    let n = s.next_notification().await;
    assert_eq!(n.summary, "Could not lock Proton Pass");
    assert!(n.body.contains("the session has no lock"), "{}", n.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn gnome_offers_the_same_unlock() {
    let s = locked_session().await;
    let ids = s.gnome_initial("pp github").await;
    assert_eq!(ids, ["unlock"]);
    let metas = s.gnome_metas(&ids).await;
    assert_eq!(meta(&metas[0], "name"), "Proton Pass is locked");
    assert_eq!(
        meta(&metas[0], "description"),
        "Press Enter to unlock and load your logins"
    );

    s.set_pins(&[CODE]);
    s.gnome_activate("unlock").await;
    assert_eq!(s.next_notification().await.summary, "Loaded 3 logins");
    assert_eq!(
        s.gnome_initial("pp github").await,
        [format!("p:{GITHUB}"), format!("p:{SSO}")]
    );
}
