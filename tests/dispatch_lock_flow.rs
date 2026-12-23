#![recursion_limit = "256"]

use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

use ghbrief::dispatch_lock::{DispatchLockAction, DispatchLockInput, dispatch_lock_at_common_dir};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn common_dir() -> std::path::PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "ghbrief_dispatch_lock_common_{}_{}",
        std::process::id(),
        id
    ));
    fs::create_dir_all(&path).expect("create synthetic git common dir");
    path
}

fn input(action: DispatchLockAction, common_dir: &std::path::Path) -> DispatchLockInput {
    DispatchLockInput {
        action,
        checkout_path: common_dir.display().to_string(),
        expected_host: None,
        expected_login: None,
        ssh_config_mode: None,
        dispatcher_id: None,
        token: None,
        reviewer_id: None,
        terminal_confirmed: None,
        cancel_confirmed: None,
        expected_reservation_id: None,
        all_stopped_confirmed: None,
        recovery_confirmed: None,
    }
}

#[test]
fn acquire_retry_does_not_grant_a_second_token() {
    let common = common_dir();
    let mut first = input(DispatchLockAction::Acquire, &common);
    first.dispatcher_id = Some("dispatcher-a".into());
    let won = dispatch_lock_at_common_dir(first, &common).expect("winner acquire");
    let token = won["token"].as_str().expect("winner token");
    assert_eq!(token.len(), 64);

    let mut retry = input(DispatchLockAction::Acquire, &common);
    retry.dispatcher_id = Some("dispatcher-b".into());
    let held = dispatch_lock_at_common_dir(retry, &common).expect("retry sees held lock");
    assert_eq!(held["status"], "held");
    assert_eq!(held["ownerMatches"], false);
    assert!(held.get("token").is_none());
    let _ = fs::remove_dir_all(common);
}

#[test]
fn begin_creation_is_once_and_cancel_is_forbidden_after_begin() {
    let common = common_dir();
    let mut acquire = input(DispatchLockAction::Acquire, &common);
    acquire.dispatcher_id = Some("dispatcher-a".into());
    let won = dispatch_lock_at_common_dir(acquire, &common).expect("acquire");
    let token = won["token"].as_str().unwrap().to_owned();

    let mut bind = input(DispatchLockAction::BindReviewer, &common);
    bind.dispatcher_id = Some("dispatcher-a".into());
    bind.token = Some(token.clone());
    bind.reviewer_id = Some("reviewer-a".into());
    dispatch_lock_at_common_dir(bind.clone(), &common).expect("bind");
    dispatch_lock_at_common_dir(bind, &common).expect("repeat bind");

    let mut begin = input(DispatchLockAction::BeginCreation, &common);
    begin.dispatcher_id = Some("dispatcher-a".into());
    begin.token = Some(token.clone());
    begin.reviewer_id = Some("reviewer-a".into());
    let started = dispatch_lock_at_common_dir(begin.clone(), &common).expect("begin");
    assert_eq!(started["status"], "creation_started");

    let repeated = dispatch_lock_at_common_dir(begin, &common).expect("repeat begin");
    assert_eq!(repeated["status"], "creation_already_started");

    let mut cancel = input(DispatchLockAction::Release, &common);
    cancel.dispatcher_id = Some("dispatcher-a".into());
    cancel.token = Some(token);
    cancel.cancel_confirmed = Some(true);
    let error = dispatch_lock_at_common_dir(cancel, &common).expect_err("cancel after begin");
    assert!(error.contains("terminal confirmation") || error.contains("Reviewer ID"));
    let _ = fs::remove_dir_all(common);
}

#[test]
fn terminal_release_requires_exact_reviewer_and_confirmation() {
    let common = common_dir();
    let mut acquire = input(DispatchLockAction::Acquire, &common);
    acquire.dispatcher_id = Some("dispatcher-a".into());
    let won = dispatch_lock_at_common_dir(acquire, &common).expect("acquire");
    let token = won["token"].as_str().unwrap().to_owned();

    let mut bind = input(DispatchLockAction::BindReviewer, &common);
    bind.dispatcher_id = Some("dispatcher-a".into());
    bind.token = Some(token.clone());
    bind.reviewer_id = Some("reviewer-a".into());
    dispatch_lock_at_common_dir(bind, &common).expect("bind");

    let mut begin = input(DispatchLockAction::BeginCreation, &common);
    begin.dispatcher_id = Some("dispatcher-a".into());
    begin.token = Some(token.clone());
    begin.reviewer_id = Some("reviewer-a".into());
    dispatch_lock_at_common_dir(begin, &common).expect("begin");

    let mut wrong = input(DispatchLockAction::Release, &common);
    wrong.dispatcher_id = Some("dispatcher-a".into());
    wrong.token = Some(token.clone());
    wrong.reviewer_id = Some("reviewer-b".into());
    wrong.terminal_confirmed = Some(true);
    assert_eq!(
        dispatch_lock_at_common_dir(wrong, &common).expect_err("wrong reviewer"),
        "Reviewer ID does not match the bound reviewer."
    );

    let mut unconfirmed = input(DispatchLockAction::Release, &common);
    unconfirmed.dispatcher_id = Some("dispatcher-a".into());
    unconfirmed.token = Some(token.clone());
    unconfirmed.reviewer_id = Some("reviewer-a".into());
    let error = dispatch_lock_at_common_dir(unconfirmed, &common).expect_err("unconfirmed");
    assert!(error.contains("terminal confirmation"));

    let mut released = input(DispatchLockAction::Release, &common);
    released.dispatcher_id = Some("dispatcher-a".into());
    released.token = Some(token);
    released.reviewer_id = Some("reviewer-a".into());
    released.terminal_confirmed = Some(true);
    let result = dispatch_lock_at_common_dir(released, &common).expect("terminal release");
    assert_eq!(result["status"], "released");
    let _ = fs::remove_dir_all(common);
}

#[test]
fn stale_owner_and_stale_token_cannot_mutate() {
    let common = common_dir();
    let mut acquire = input(DispatchLockAction::Acquire, &common);
    acquire.dispatcher_id = Some("dispatcher-a".into());
    let won = dispatch_lock_at_common_dir(acquire, &common).expect("acquire");
    let token = won["token"].as_str().unwrap();

    let mut stale = input(DispatchLockAction::BindReviewer, &common);
    stale.dispatcher_id = Some("stale-owner".into());
    stale.token = Some(token.into());
    stale.reviewer_id = Some("reviewer-a".into());
    let error = dispatch_lock_at_common_dir(stale, &common).expect_err("stale owner");
    assert!(error.contains("does not own"));

    let mut stale_token = input(DispatchLockAction::Release, &common);
    stale_token.dispatcher_id = Some("dispatcher-a".into());
    stale_token.token =
        Some("0000000000000000000000000000000000000000000000000000000000000000".into());
    stale_token.cancel_confirmed = Some(true);
    let error = dispatch_lock_at_common_dir(stale_token, &common).expect_err("stale token");
    assert!(error.contains("does not own"));
    let _ = fs::remove_dir_all(common);
}

#[test]
fn administrative_recovery_is_scoped_to_one_unbound_reservation() {
    use DispatchLockAction::*;
    let common = common_dir();
    let mut acquire = input(Acquire, &common);
    acquire.dispatcher_id = Some("dispatcher-a".into());
    let run = |request| dispatch_lock_at_common_dir(request, &common).unwrap();
    let won = run(acquire.clone());
    let held = run(input(Status, &common));
    let id = held["reservationId"].as_str().unwrap();
    assert!(id.starts_with("r1-"));
    assert!(!held.to_string().contains(won["token"].as_str().unwrap()));
    let mut request = input(Recover, &common);
    request.dispatcher_id = acquire.dispatcher_id.clone();
    request.expected_reservation_id = Some(id.into());
    let reject = |request| dispatch_lock_at_common_dir(request, &common).unwrap_err();
    assert!(reject(request.clone()).contains("confirmations"));
    request.all_stopped_confirmed = Some(true);
    assert!(reject(request.clone()).contains("confirmations"));
    request.recovery_confirmed = Some(true);
    assert!(reject(request.clone()).contains("not enabled"));
    request.token = Some("unexpected".into());
    assert!(reject(request).contains("mix recovery"));

    run_recovery_process(&common, id, "success");
    assert_eq!(run(input(Status, &common))["status"], "free");
    let next = run(acquire);
    run_recovery_process(&common, id, "changed");
    let held = run(input(Status, &common));
    let next_id = held["reservationId"].as_str().unwrap();
    assert_ne!(id, next_id);
    let mut bind = input(BindReviewer, &common);
    bind.dispatcher_id = Some("dispatcher-a".into());
    bind.token = Some(next["token"].as_str().unwrap().into());
    bind.reviewer_id = Some("reviewer".into());
    run(bind.clone());
    run_recovery_process(&common, next_id, "unbound");
    bind.action = BeginCreation;
    run(bind);
    run_recovery_process(&common, next_id, "unbound");
    assert_eq!(run(input(Status, &common))["creationStarted"], true);
    fs::remove_dir_all(common).unwrap();
}

fn run_recovery_process(common: &std::path::Path, id: &str, outcome: &str) {
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "isolated_recovery_request"])
        .current_dir(common)
        .env("GHBRIEF_RECOVER_RESERVATION", id)
        .env("GHBRIEF_TEST_RECOVERY", outcome)
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn isolated_recovery_request() {
    let Ok(outcome) = std::env::var("GHBRIEF_TEST_RECOVERY") else {
        return;
    };
    let common = std::env::current_dir().unwrap();
    let mut request = input(DispatchLockAction::Recover, &common);
    request.expected_reservation_id = Some(std::env::var("GHBRIEF_RECOVER_RESERVATION").unwrap());
    request.all_stopped_confirmed = Some(true);
    request.recovery_confirmed = Some(true);
    request.dispatcher_id = Some("wrong-owner".into());
    assert!(dispatch_lock_at_common_dir(request.clone(), &common).is_err());
    request.dispatcher_id = Some("dispatcher-a".into());
    let result = dispatch_lock_at_common_dir(request, &common);
    if outcome == "success" {
        assert_eq!(result.unwrap()["status"], "recovered");
    } else {
        assert!(result.unwrap_err().contains(&outcome));
    }
}

#[test]
fn cancellation_before_begin_and_restart_persistence() {
    let common = common_dir();
    let mut acquire = input(DispatchLockAction::Acquire, &common);
    acquire.dispatcher_id = Some("dispatcher-a".into());
    let won = dispatch_lock_at_common_dir(acquire, &common).expect("acquire");
    let token = won["token"].as_str().unwrap().to_owned();

    let mut status = input(DispatchLockAction::Status, &common);
    status.dispatcher_id = Some("dispatcher-a".into());
    let held =
        dispatch_lock_at_common_dir(status, &common).expect("status after simulated restart");
    assert_eq!(held["held"], true);

    let mut cancel = input(DispatchLockAction::Release, &common);
    cancel.dispatcher_id = Some("dispatcher-a".into());
    cancel.token = Some(token);
    cancel.reviewer_id = Some("previous-reviewer".into());
    cancel.terminal_confirmed = Some(true);
    let error = dispatch_lock_at_common_dir(cancel.clone(), &common).expect_err("stale reviewer");
    assert!(error.contains("No reviewer is bound"));
    let status = input(DispatchLockAction::Status, &common);
    let held = dispatch_lock_at_common_dir(status, &common).expect("still held");
    assert_eq!(held["status"], "held");
    assert!(held["reviewerId"].is_null());
    assert_eq!(held["creationStarted"], false);

    cancel.reviewer_id = None;
    cancel.terminal_confirmed = None;
    cancel.cancel_confirmed = Some(true);
    let released = dispatch_lock_at_common_dir(cancel, &common).expect("cancel before begin");
    assert_eq!(released["status"], "released");

    let status = input(DispatchLockAction::Status, &common);
    let free = dispatch_lock_at_common_dir(status, &common).expect("free after restart");
    assert_eq!(free["status"], "free");
    let _ = fs::remove_dir_all(common);
}

#[test]
fn cross_process_acquire_helper() {
    let Some(common) = std::env::var_os("GHBRIEF_LOCK_TEST_COMMON") else {
        return;
    };
    let dispatcher =
        std::env::var("GHBRIEF_LOCK_TEST_DISPATCHER").unwrap_or_else(|_| "helper".into());
    let common = std::path::PathBuf::from(common);
    fs::create_dir_all(&common).expect("create cross-process git common dir");
    let mut acquire = input(DispatchLockAction::Acquire, &common);
    acquire.dispatcher_id = Some(dispatcher);
    eprintln!("ready");
    let mut signal = String::new();
    std::io::stdin()
        .read_line(&mut signal)
        .expect("wait for start");
    assert_eq!(signal, "start\n");
    let result = dispatch_lock_at_common_dir(acquire, &common).expect("helper acquire");
    match result["status"].as_str() {
        Some("acquired") => println!("acquired"),
        Some("held") => println!("held"),
        Some(status) => panic!("unexpected helper status: {status}"),
        None => panic!("helper response has no status"),
    }
}

#[cfg(unix)]
#[test]
fn cross_process_acquire_is_atomic() {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    let fixture = common_dir();
    fs::create_dir_all(&fixture).expect("create Git fixture root");
    fs::create_dir_all(fixture.join(".git")).expect("create synthetic Git common dir");

    let common =
        fs::canonicalize(fixture.join(".git")).expect("canonicalize Git fixture common dir");
    let test_bin = std::env::current_exe().expect("test executable");
    let mut children = Vec::new();
    for index in 0..2 {
        let mut child = Command::new(&test_bin)
            .arg("--exact")
            .arg("cross_process_acquire_helper")
            .arg("--nocapture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GHBRIEF_LOCK_TEST_COMMON", &common)
            .env(
                "GHBRIEF_LOCK_TEST_DISPATCHER",
                format!("dispatcher-{index}"),
            )
            .spawn()
            .unwrap_or_else(|error| panic!("spawn helper {index}: {error}"));

        let mut ready = [0; 6];
        child
            .stderr
            .as_mut()
            .expect("helper stderr")
            .read_exact(&mut ready)
            .expect("wait for helper");
        assert_eq!(&ready, b"ready\n");
        children.push((index, child));
    }
    for (_, child) in &mut children {
        child
            .stdin
            .take()
            .expect("helper stdin")
            .write_all(b"start\n")
            .expect("release helper");
    }

    let mut statuses = Vec::new();
    for (index, mut child) in children {
        let mut stdout = String::new();
        child
            .stdout
            .take()
            .expect("helper stdout")
            .read_to_string(&mut stdout)
            .unwrap_or_else(|error| panic!("read helper {index} stdout: {error}"));
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .expect("helper stderr")
            .read_to_string(&mut stderr)
            .unwrap_or_else(|error| panic!("read helper {index} stderr: {error}"));
        let status = child
            .wait()
            .unwrap_or_else(|error| panic!("wait helper {index}: {error}"));
        eprintln!("helper={index} status={status:?} stdout={stdout:?} stderr={stderr:?}",);
        assert!(
            status.success(),
            "helper {index} exited unsuccessfully: {status:?}"
        );
        statuses.push((stdout, stderr));
    }

    let mut acquired = 0;
    let mut held = 0;
    for (stdout, _) in &statuses {
        acquired += usize::from(stdout.lines().any(|line| line == "acquired"));
        held += usize::from(stdout.lines().any(|line| line == "held"));
    }
    assert_eq!(
        acquired, 1,
        "expected exactly one acquired result: {statuses:?}"
    );
    assert_eq!(held, 1, "expected exactly one held result: {statuses:?}");
    let mut status = input(DispatchLockAction::Status, &common);
    status.dispatcher_id = Some("dispatcher-0".into());
    let held = dispatch_lock_at_common_dir(status, &common).expect("status");
    assert_eq!(held["held"], true);
    fs::remove_dir_all(&fixture).expect("clean entire cross-process fixture");
}

#[test]
fn regular_file_storage_is_rejected() {
    let common = common_dir();
    let storage = common.join("ghbrief-dispatch-lock");
    fs::write(&storage, "keep").unwrap();
    let status = input(DispatchLockAction::Status, &common);
    let error = dispatch_lock_at_common_dir(status, &common).unwrap_err();
    assert!(error.contains("not a directory"));
    assert_eq!(fs::read_to_string(storage).unwrap(), "keep");
    fs::remove_dir_all(common).unwrap();
}

#[cfg(unix)]
#[test]
fn symlink_storage_is_rejected() {
    use std::os::unix::fs::symlink;
    let common = common_dir();
    let target = common_dir();
    let storage = common.join("ghbrief-dispatch-lock");
    symlink(&target, &storage).expect("create symlink");

    let mut acquire = input(DispatchLockAction::Acquire, &common);
    acquire.dispatcher_id = Some("dispatcher-a".into());
    let error = dispatch_lock_at_common_dir(acquire, &common).expect_err("symlink rejected");
    assert!(error.contains("symlink") || error.contains("real directory"));
    let _ = fs::remove_dir_all(common);
    let _ = fs::remove_dir_all(target);
}
