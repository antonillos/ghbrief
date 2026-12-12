#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use ghbrief::ci_runs::{ci_run_status_with_gh, ci_runs_with_gh};
use serde_json::{Value, json};

const SHA: &str = "6f4ad1bd64e436727c519daf962452c3022e7ce9";
const OTHER: &str = "0000000000000000000000000000000000000000";
static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Mock(PathBuf);

impl Mock {
    fn new(routes: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ghbrief-runs-{}-{n}", std::process::id()));
        fs::write(
            &path,
            format!(
                r#"#!/bin/sh
set -eu
case "$*" in
  'auth status '*) echo '{{"hosts":{{"github.com":[{{"active":true,"login":"antonillos"}}]}}}}' ;;
  {routes}
  *) echo "Unexpected command: $*" >&2; exit 7 ;;
esac
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn run(id: i64, sha: &str) -> Value {
    json!({"id": id, "head_sha": sha, "head_branch": "main", "event": "push",
        "run_attempt": 1, "status": "in_progress", "html_url": "https://example.com/run"})
}

#[tokio::test]
async fn discovery_checks_exact_sha_and_reports_page_boundaries() {
    let first = json!({"total_count": 31, "workflow_runs": [run(49034202871, SHA), run(2, OTHER)]});
    let last = json!({"total_count": 31, "workflow_runs": [run(3, SHA), run(4, SHA)]});
    let mock = Mock::new(&format!(
        r#"
      *"GET repos/antonillos/cargo-mcp/actions/workflows/ci.yml/runs -f head_sha={SHA} -f per_page=30 -f page=1 -f event=push -f branch=main") echo '{first}' ;;
      *" -f page=2 -f event=push -f branch=main") echo '{last}' ;;
    "#
    ));
    let mut args = json!({"owner":"antonillos", "repo":"cargo-mcp", "head_sha":SHA,
        "workflow":"ci.yml", "event":"push", "branch":"main"});
    let first = ci_runs_with_gh(serde_json::from_value(args.clone()).unwrap(), &mock.0)
        .await
        .unwrap();
    assert_eq!(first["viewer"], "antonillos");
    assert_eq!(first["runsReturned"], 1);
    assert_eq!(first["runs"][0]["id"], 49034202871_i64);
    assert_eq!(first["matchState"], "partial");
    assert_eq!(first["nextPage"], 2);

    args["page"] = json!(2);
    let last = ci_runs_with_gh(serde_json::from_value(args.clone()).unwrap(), &mock.0)
        .await
        .unwrap();
    assert_eq!(last["matchState"], "multipleMatches");
    assert!(last["nextPage"].is_null());

    let empty = Mock::new(r#"*"page=1"*) echo '{"total_count":0,"workflow_runs":[]}' ;;"#);
    args["page"] = json!(1);
    let reply = ci_runs_with_gh(serde_json::from_value(args.clone()).unwrap(), &empty.0)
        .await
        .unwrap();
    assert_eq!(reply["matchState"], "noVisibleMatches");

    args["head_sha"] = json!("6f4ad1b");
    let error = ci_runs_with_gh(serde_json::from_value(args).unwrap(), &mock.0)
        .await
        .unwrap_err();
    assert!(error.contains("40-character"));
}

#[tokio::test]
async fn run_status_pins_attempt_and_reports_live_steps_without_logs() {
    let run = run(49034202871, SHA);
    let jobs = json!({"total_count":2,"jobs":[
        {"id":10,"run_id":49034202871_i64,"head_sha":SHA,"run_attempt":1,
         "name":"crap","status":"completed","conclusion":"success"},
        {"id":11,"run_id":49034202871_i64,"head_sha":SHA,"run_attempt":1,
         "name":"security","status":"in_progress","steps":[
             {"name":"Checkout","number":1,"status":"completed"},
             {"name":"Install cargo-deny","number":2,"status":"in_progress"}
         ]}
    ]});
    let mock = Mock::new(&format!(
        r#"
      *"actions/runs/49034202871") echo '{run}' ;;
      *"actions/runs/49034202871/attempts/1/jobs?page=1&per_page=100") echo '{jobs}' ;;
    "#
    ));
    let mut args = json!({"owner":"antonillos","repo":"cargo-mcp",
        "workflow_run_id":"49034202871","expected_head_sha":SHA});
    let reply = ci_run_status_with_gh(serde_json::from_value(args.clone()).unwrap(), &mock.0)
        .await
        .unwrap();
    assert_eq!(reply["run"]["runAttempt"], 1);
    assert_eq!(reply["jobs"][0]["conclusion"], "success");
    assert!(reply["jobs"][0]["activeStep"].is_null());
    assert_eq!(reply["jobs"][1]["activeStep"]["name"], "Install cargo-deny");
    args["expected_head_sha"] = json!(OTHER);
    let error = ci_run_status_with_gh(serde_json::from_value(args).unwrap(), &mock.0)
        .await
        .unwrap_err();
    assert!(error.contains("did not match expected_head_sha"));

    let mut mixed = jobs;
    mixed["jobs"][0]["run_attempt"] = json!(2);
    let mock = Mock::new(&format!(
        r#"
      *"actions/runs/49034202871/attempts/1") echo '{run}' ;;
      *"actions/runs/49034202871/attempts/1/jobs?page=1&per_page=100") echo '{mixed}' ;;
    "#
    ));
    let args = json!({"owner":"antonillos","repo":"cargo-mcp",
        "workflow_run_id":"49034202871/1","expected_head_sha":SHA});
    let error = ci_run_status_with_gh(serde_json::from_value(args).unwrap(), &mock.0)
        .await
        .unwrap_err();
    assert!(error.contains("does not belong to the requested run"));
}
