//! The test helpers leave no processes behind, whichever way a test ends.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const HOLD_BUS: &str = "PPS_TEST_HOLD_BUS";

#[test]
fn a_panic_during_setup_stops_the_bus() {
    let dir = tempfile::tempdir().unwrap();
    let mut pid = 0;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (dbus, _address) = common::start_dbus(dir.path());
        pid = dbus.id();
        panic!("setup failed after the bus started");
    }));
    assert!(result.is_err());
    assert!(pid != 0);
    assert_gone(pid);
}

#[test]
fn killing_the_test_process_stops_the_bus() {
    let mut holder = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "holds_a_bus", "--ignored", "--nocapture"])
        .env(HOLD_BUS, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = BufReader::new(holder.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("dbus-daemon pid ")?.parse::<u32>().ok())
        .expect("the holder printed no dbus-daemon pid");
    assert!(is_alive(pid), "the bus should run while its holder does");

    holder.kill().unwrap();
    holder.wait().unwrap();
    assert_gone(pid);
}

/// Started by `killing_the_test_process_stops_the_bus`: holds a bus until it is killed.
#[test]
#[ignore = "run only by killing_the_test_process_stops_the_bus"]
fn holds_a_bus() {
    if std::env::var_os(HOLD_BUS).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (dbus, _address) = common::start_dbus(dir.path());
    println!("dbus-daemon pid {}", dbus.id());
    std::thread::sleep(Duration::from_secs(60));
}

fn assert_gone(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_alive(pid) {
        assert!(Instant::now() < deadline, "dbus-daemon {pid} still runs");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Running, as opposed to exited, a zombie, or another program that reused the pid.
fn is_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // `pid (comm) state ...`, where comm may contain spaces and parentheses.
    let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
        return false;
    };
    let comm = &stat[open + 1..close];
    let state = stat[close + 1..].split_whitespace().next();
    comm == "dbus-daemon" && state != Some("Z")
}
