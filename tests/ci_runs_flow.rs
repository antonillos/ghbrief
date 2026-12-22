#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use ghbrief::ci_runs::{ci_run_status_with_gh, ci_runs_with_gh};
use ghbrief::gh::{WhoamiInput, whoami_with_gh};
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

#[tokio::test]
async fn whoami_verifies_the_api_viewer_against_the_active_login() {
    let mock = Mock::new(
        r#"*"graphql --hostname github.com -f query={ viewer { login } }") echo '{"data":{"viewer":{"login":"antonillos"}}}' ;;"#,
    );
    let identity = whoami_with_gh(WhoamiInput { host: None }, &mock.0)
        .await
        .unwrap();
    assert_eq!(
        identity,
        json!({"host":"github.com", "viewer":"antonillos"})
    );

    let mismatch = Mock::new(
        r#"*"graphql --hostname github.com -f query={ viewer { login } }") echo '{"data":{"viewer":{"login":"other"}}}' ;;"#,
    );
    let error = whoami_with_gh(WhoamiInput { host: None }, &mismatch.0)
        .await
        .unwrap_err();
    assert!(error.contains("identity differs"));

    let invalid = whoami_with_gh(
        WhoamiInput {
            host: Some("--bad-host".into()),
        },
        &mock.0,
    )
    .await
    .unwrap_err();
    assert_eq!(invalid, "Supply a valid GitHub hostname.");
}

fn run(id: i64, sha: &str) -> Value {
    json!({"id": id, "head_sha": sha, "head_branch": "main", "event": "push",
        "run_attempt": 1, "status": "in_progress", "html_url": "https://example.com/run"})
}

#[tokio::test]
async fn discovery_checks_exact_sha_and_reports_page_boundaries() {
    let mut pull_request_run = run(49034202871, SHA);
    pull_request_run["event"] = json!("pull_request");
    pull_request_run["status"] = json!("completed");
    pull_request_run["conclusion"] = json!("success");
    let mut startup_failure = run(5, SHA);
    startup_failure["event"] = json!("pull_request_target");
    startup_failure["status"] = json!("completed");
    startup_failure["conclusion"] = json!("startup_failure");
    let mut other_head = pull_request_run.clone();
    other_head["id"] = json!(2);
    other_head["head_sha"] = json!(OTHER);
    let first = json!({
        "total_count": 31,
        "workflow_runs": [pull_request_run.clone(), other_head, startup_failure]
    });
    let mut second_pull_request_run = pull_request_run.clone();
    second_pull_request_run["id"] = json!(4);
    let last = json!({
        "total_count": 31,
        "workflow_runs": [pull_request_run, second_pull_request_run]
    });
    let mock = Mock::new(&format!(
        r#"
      *"GET repos/antonillos/cargo-mcp/actions/workflows/ci.yml/runs -f head_sha={SHA} -f per_page=30 -f page=1 -f event=pull_request -f branch=main") echo '{first}' ;;
      *" -f page=2 -f event=pull_request -f branch=main") echo '{last}' ;;
    "#
    ));
    let mut args = json!({"owner":"antonillos", "repo":"cargo-mcp", "head_sha":SHA,
        "workflow":"ci.yml", "event":"pull_request", "branch":"main"});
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

fn pr_status_mock(pr: Value) -> Mock {
    let reply = json!({"data":{"viewer":{"login":"antonillos"},
        "repository":{"pullRequest":pr}}});
    Mock::new(&format!(
        r#"*" graphql "*" -f owner=antonillos -f repo=makevn -F number=343") echo '{reply}' ;;"#
    ))
}

fn pr_status_args(expected: &str) -> ghbrief::ci_runs::CiStatusInput {
    serde_json::from_value(json!({"owner":"antonillos","repo":"makevn","number":343,
        "expected_head_sha":expected}))
    .unwrap()
}

fn pr_snapshot(state: &str, check_state: &str, rollup_sha: &str) -> Value {
    json!({"headRefOid":SHA,"mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED",
    "statusCheckRollup":{"state":state,"commit":{"oid":rollup_sha},"contexts":{
        "totalCount":152,
        "checkRunCountsByState":[{"state":"SUCCESS","count":150},
            {"state":check_state,"count":1}],
        "statusContextCountsByState":[{"state":"SUCCESS","count":1}]
    }}})
}

#[tokio::test]
async fn pr_ci_status_uses_rollup_totals_and_reports_merge_state() {
    use ghbrief::ci_runs::ci_status_with_gh;

    for (state, check_state, verdict, completed) in [
        ("PENDING", "QUEUED", "pending", 151),
        ("FAILURE", "QUEUED", "failing", 151),
        ("SUCCESS", "NEUTRAL", "passing", 152),
    ] {
        let mock = pr_status_mock(pr_snapshot(state, check_state, SHA));
        let reply = ci_status_with_gh(pr_status_args(SHA), &mock.0)
            .await
            .unwrap();
        assert_eq!(reply["viewer"], "antonillos");
        assert_eq!(reply["headSha"], SHA);
        assert_eq!(reply["mergeable"], "MERGEABLE");
        assert_eq!(reply["mergeStateStatus"], "BLOCKED");
        assert_eq!(
            reply["checks"],
            json!({
                "state":verdict,"effectiveState":verdict,"supersededCancellations":null,"rollupState":state,"completed":completed,"total":152
            })
        );
    }

    let mock = pr_status_mock(json!({"headRefOid":SHA,"statusCheckRollup":null}));
    let reply = ci_status_with_gh(pr_status_args(SHA), &mock.0)
        .await
        .unwrap();
    assert_eq!(reply["checks"]["state"], "noChecks");
    assert_eq!(reply["checks"]["total"], 0);
}

#[tokio::test]
async fn pr_ci_status_preserves_failure_with_all_checks_completed() {
    let mut pr = pr_snapshot("FAILURE", "CANCELLED", SHA);
    pr["statusCheckRollup"]["contexts"] = json!({
        "totalCount": 38,
        "checkRunCountsByState": [
            {"state": "SUCCESS", "count": 21},
            {"state": "SKIPPED", "count": 15},
            {"state": "CANCELLED", "count": 2}
        ],
        "statusContextCountsByState": []
    });
    let mock = pr_status_mock(pr);
    let reply = ghbrief::ci_runs::ci_status_with_gh(pr_status_args(SHA), &mock.0)
        .await
        .unwrap();
    assert_eq!(
        reply["checks"],
        json!({"state": "failing", "effectiveState":"failing", "supersededCancellations":null, "rollupState": "FAILURE", "completed": 38, "total": 38})
    );
}

#[tokio::test]
async fn effective_status_requires_verified_later_success() {
    let cancelled = json!({"__typename":"CheckRun","name":"qa","status":"COMPLETED",
        "conclusion":"CANCELLED","checkSuite":{"commit":{"oid":SHA},"app":{"id":"a"},
        "workflowRun":{"workflow":{"id":"w"},"event":"pull_request","runNumber":1}}});
    for (path, value, expected) in [
        ("/name", json!("qa"), "passing"),
        ("/name", json!("other"), "failing"),
        ("/checkSuite/app/id", json!("b"), "failing"),
        ("/checkSuite/commit/oid", json!(OTHER), "failing"),
        ("/checkSuite/workflowRun/workflow/id", json!("x"), "failing"),
        ("/checkSuite/workflowRun/event", json!("push"), "failing"),
        ("/checkSuite/workflowRun/runNumber", json!(1), "failing"),
        ("/checkSuite", Value::Null, "failing"),
        ("/conclusion", json!("FAILURE"), "failing"),
    ] {
        let mut later = cancelled.clone();
        later["conclusion"] = json!("SUCCESS");
        later["checkSuite"]["workflowRun"]["runNumber"] = json!(2);
        *later.pointer_mut(path).unwrap() = value;
        let mut pr = pr_snapshot("FAILURE", "CANCELLED", SHA);
        pr["statusCheckRollup"]["contexts"] = json!({
            "totalCount":2,"pageInfo":{"hasNextPage":false},"nodes":[cancelled,later],
            "checkRunCountsByState":[{"state":"CANCELLED","count":1},{"state":later["conclusion"],"count":1}],
            "statusContextCountsByState":[]
        });
        let mock = pr_status_mock(pr);
        let reply = ghbrief::ci_runs::ci_status_with_gh(pr_status_args(SHA), &mock.0)
            .await
            .unwrap();
        let checks = &reply["checks"];
        assert_eq!(checks["state"], "failing");
        assert_eq!(checks["effectiveState"], expected, "{path}");
        assert_eq!(
            checks["supersededCancellations"],
            u64::from(expected == "passing")
        );
    }
}

#[tokio::test]
async fn pr_ci_status_rejects_mismatched_shas() {
    use ghbrief::ci_runs::ci_status_with_gh;

    let mock = pr_status_mock(pr_snapshot("SUCCESS", "SUCCESS", SHA));
    let error = ci_status_with_gh(pr_status_args(OTHER), &mock.0)
        .await
        .unwrap_err();
    assert!(error.contains("did not match expected_head_sha"));

    let mock = pr_status_mock(pr_snapshot("SUCCESS", "SUCCESS", OTHER));
    let error = ci_status_with_gh(pr_status_args(SHA), &mock.0)
        .await
        .unwrap_err();
    assert!(error.contains("does not belong to the pull request head"));
}

#[tokio::test]
async fn status_accepts_git_refs_and_rejects_ambiguous_selectors() {
    use ghbrief::ci_runs::ci_status_with_gh;
    for object in [
        json!({"headRefOid":SHA}),
        json!({"target":{"headRefOid":SHA}}),
    ] {
        let reply =
            json!({"data":{"viewer":{"login":"antonillos"},"repository":{"object":object}}});
        let mock = Mock::new(&format!(r#"*" -f ref=feature/a") echo '{reply}' ;;"#));
        let mut args = pr_status_args(SHA);
        args.number = None;
        args.r#ref = Some("feature/a".into());
        let reply = ci_status_with_gh(args, &mock.0).await.unwrap();
        assert_eq!(reply["headSha"], SHA);
        assert!(reply["mergeable"].is_null());
        let mut invalid = pr_status_args(SHA);
        invalid.r#ref = Some("main".into());
        assert!(ci_status_with_gh(invalid, &mock.0).await.is_err());
    }
}

#[tokio::test]
async fn branch_only_discovery_and_http_errors() {
    let mock = Mock::new(&format!(
        r#"
    *"runs -f per_page=30 -f page=1 -f branch=main") echo '{}' ;;
    *"branch=private") echo 'gh: Forbidden (HTTP 403)' >&2; exit 1 ;;
    *"branch=gone") echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
    "#,
        json!({"total_count":1,"workflow_runs":[run(5,SHA)]})
    ));
    for (branch, expected) in [
        ("main", ""),
        ("private", "403 Forbidden"),
        ("gone", "404 Not Found"),
        ("", "head_sha or branch"),
    ] {
        let args =
            serde_json::from_value(json!({"owner":"antonillos","repo":"makevn","branch":branch}))
                .unwrap();
        let reply = ci_runs_with_gh(args, &mock.0).await;
        if expected.is_empty() {
            assert_eq!(reply.unwrap()["runs"][0]["id"], 5);
        } else {
            assert!(reply.unwrap_err().contains(expected));
        }
    }
}

#[tokio::test]
async fn workflow_artifact_lookup_pins_the_latest_matching_run() {
    use ghbrief::ci_artifacts::ci_artifacts;
    let mock = Mock::new(
        r#"
    *"actions/workflows/ci.yml/runs -f per_page=1 -f branch=main") echo '{"workflow_runs":[{"id":99}]}' ;;
    *"actions/runs/99/artifacts "*) echo '{"total_count":0,"artifacts":[]}' ;;
    "#,
    );
    let mut args =
        json!({"owner":"antonillos","repo":"makevn","workflow":"ci.yml","branch":"main"});
    let reply = ci_artifacts(serde_json::from_value(args.clone()).unwrap(), &mock.0)
        .await
        .unwrap();
    assert_eq!(reply["runId"], 99);
    args["page"] = json!(2);
    assert!(
        ci_artifacts(serde_json::from_value(args).unwrap(), &mock.0)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn artifact_pages_keep_api_counts_when_filtering() {
    use ghbrief::ci_artifacts::ci_artifacts;
    let listing = json!({"total_count":2,"artifacts":[{"id":7,"name":"report","expired":false,
        "size_in_bytes":22,"workflow_run":{"id":4,"head_sha":SHA,"head_branch":"main"}}]});
    let mock = Mock::new(&format!(
        r#"*"actions/runs/4/artifacts -f per_page=1 -f page="*" -f name=report") echo '{listing}' ;;"#
    ));
    let mut args = json!({"owner":"antonillos","repo":"makevn","workflow_run_id":4,"name":"report",
        "limit":1,"head_sha":OTHER,"branch":"main"});
    let first = ci_artifacts(serde_json::from_value(args.clone()).unwrap(), &mock.0)
        .await
        .unwrap();
    assert_eq!(first["artifactsFetched"], 1);
    assert_eq!(first["artifactsReturned"], 0);
    assert_eq!(first["nextPage"], 2);
    args["page"] = json!(2);
    args["head_sha"] = json!(SHA);
    let last = ci_artifacts(serde_json::from_value(args.clone()).unwrap(), &mock.0)
        .await
        .unwrap();
    assert_eq!(last["artifacts"][0]["runId"], 4);
    assert!(last["nextPage"].is_null());
    args["limit"] = json!(101);
    assert!(
        ci_artifacts(serde_json::from_value(args).unwrap(), &mock.0)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn artifact_download_preserves_existing_files_and_cleans_up_failures() {
    use ghbrief::ci_artifacts::ci_artifact_download;
    let mock = Mock::new(
        r#"
    *artifacts/7) echo '{"id":7,"expired":false,"size_in_bytes":22}' ;;
    *artifacts/7/zip) printf 'PK\005\006'; dd if=/dev/zero bs=18 count=1 2>/dev/null ;;
    *artifacts/8) echo '{"id":8,"expired":true}' ;;
    *artifacts/9) echo '{"id":9,"expired":false,"size_in_bytes":22}' ;;
    *artifacts/9/zip) printf 'PK\003\004' ;;
    "#,
    );
    let dest = mock.0.with_extension("zip");
    let args = |id: u64| {
        serde_json::from_value(json!({"owner":"antonillos","repo":"makevn",
        "artifact_id":id,"dest":dest}))
        .unwrap()
    };
    for id in [8, 9] {
        assert!(ci_artifact_download(args(id), &mock.0).await.is_err());
        assert!(!dest.exists());
        assert!(!dest.with_extension("zip.part").exists());
    }
    let reply = ci_artifact_download(args(7), &mock.0).await.unwrap();
    assert_eq!(reply["sizeInBytes"], 22);
    fs::write(&dest, "existing").unwrap();
    assert!(ci_artifact_download(args(7), &mock.0).await.is_err());
    assert_eq!(fs::read_to_string(&dest).unwrap(), "existing");
    fs::remove_file(dest).unwrap();
}

#[test]
fn mergeability_preserves_unknown_state() {
    use ghbrief::review::mergeable_flag;
    assert_eq!(mergeable_flag(&json!("MERGEABLE")), Some(true));
    assert_eq!(mergeable_flag(&json!("CONFLICTING")), Some(false));
    assert_eq!(mergeable_flag(&json!("UNKNOWN")), None);
}

#[test]
fn retained_checks_link_to_actions_runs() {
    let mut checks = json!({"contexts":{"nodes":[
        {"detailsUrl":"https://github.com/o/r/actions/runs/123/job/9"},
        {"detailsUrl":"https://example.com/?next=/actions/runs/99"},
        {"detailsUrl":"https://github.com/o/r/actions/runs/invalid"}
    ]}});
    ghbrief::review::compact_checks(&mut checks);
    let nodes = &checks["contexts"]["nodes"];
    assert_eq!(nodes[0]["runId"], 123);
    assert!(nodes[1]["runId"].is_null());
    assert!(nodes[2]["runId"].is_null());
}
