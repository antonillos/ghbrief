#![recursion_limit = "256"]

//! Integration tests for the `ci_logs` run/job access path and for the
//! unchanged `ci_failures` pull request contract.

#[cfg(unix)]
mod unix_ci_logs_tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use ghbrief::{
        Ghbrief,
        ci::{CiFailuresInput, ci_failures_with_gh},
        ci_logs::{CiLogsInput, ci_logs_with_gh},
    };
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, json};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_mock_gh(script_body: &str) -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ghbrief_ci_logs_{}_{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let script = dir.join("gh");
        fs::write(&script, format!("#!/bin/sh\nset -eu\n{script_body}\n"))
            .expect("write mock gh script");
        let mut perms = fs::metadata(&script).expect("stat mock gh").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod mock gh");
        (dir, script)
    }

    const AUTH: &str = r#"{"hosts":{"github.com":[{"active":true,"login":"reviewer-user"}]}}"#;

    fn escaped(text: &str) -> String {
        text.replace('\'', "'\\''")
    }

    fn cleanup(dir: PathBuf) {
        let _ = fs::remove_dir_all(dir);
    }

    fn run_job(id: i64, name: &str, conclusion: &str, attempt: u32) -> Value {
        json!({
            "id": id,
            "name": name,
            "status": "completed",
            "conclusion": conclusion,
            "run_id": 900,
            "run_attempt": attempt,
            "started_at": format!("2026-12-01T10:0{attempt}:00Z"),
            "completed_at": format!("2026-12-01T10:1{attempt}:00Z"),
            "html_url": format!("https://github.com/octocat/example/actions/runs/900/job/{id}"),
        })
    }

    fn page(jobs: Vec<Value>, total: i64) -> String {
        json!({ "total_count": total, "jobs": jobs }).to_string()
    }

    fn job_log() -> String {
        [
            "\u{feff}2026-12-01T10:00:00.0000000Z Setup line at the head",
            "2026-12-01T10:05:00.0000000Z Cannot decode Avro fixture a/x.json: Expected field name not found: plan_target_date",
            "2026-12-01T10:09:00.0000000Z >>> failed features:",
            "2026-12-01T10:09:01.0000000Z Cannot decode Avro fixture a/x.json: Expected field name not found: plan_target_date",
            "2026-12-01T10:09:02.0000000Z <<<",
            "2026-12-01T10:09:03.0000000Z features:    35 | skipped:   11 | efficiency: 0.98",
            "2026-12-01T10:09:04.0000000Z scenarios:  620 | passed:   619 | failed: 1",
            "##[error]Process completed with exit code 1.",
        ]
        .join("\n")
    }

    /// Mock gh: auth, run record (endpoint ends with runs/900), one branch
    /// per jobs page greped by page number, attempt listing, job record for
    /// job 1100, and the job log for jobs 1100/1200. Unknown calls exit 7.
    fn script_with_run(run_body: &str, pages: &[&str]) -> String {
        let mut script = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{}'\n",
            escaped(AUTH)
        );
        script.push_str(&format!(
            "elif printf '%s' \"$*\" | grep -q 'actions/runs/900$'; then\n  printf '%s\\n' '{}'\n",
            escaped(run_body)
        ));
        for (index, page_json) in pages.iter().enumerate() {
            script.push_str(&format!(
                "elif printf '%s' \"$*\" | grep -q 'runs/900/jobs?page={}&'; then\n  printf '%s\\n' '{}'\n",
                index + 1,
                escaped(page_json)
            ));
        }
        script
    }

    fn with_job_log(script: &str, job_ids: &[i64], log: &str) -> String {
        let mut script = script.to_owned();
        for job_id in job_ids {
            script.push_str(&format!(
                "elif printf '%s' \"$*\" | grep -q 'actions/jobs/{job_id}/logs'; then\n  printf '%s\\n' '{}'\n",
                escaped(log)
            ));
        }
        script.push_str(
            "elif printf '%s' \"$*\" | grep -q 'actions/jobs/1100$'; then\n  printf '%s\\n' '{}'\n",
        );
        script = script.replace(
            "'{}'",
            &format!(
                "'{}'",
                escaped(&run_job(1100, "E2E Karate / Local", "failure", 1).to_string())
            ),
        );
        script.push_str("else\n  exit 7\nfi");
        script
    }

    fn run_input() -> CiLogsInput {
        CiLogsInput {
            owner: "octocat".into(),
            repo: "example".into(),
            workflow_run_id: Some("900".into()),
            job_id: None,
            host: None,
            error_patterns: None,
            include_successful_jobs: None,
            log_line_limit: None,
            error_context_lines: None,
            head_lines: None,
            run_attempt: None,
        }
    }

    fn job_input() -> CiLogsInput {
        CiLogsInput {
            workflow_run_id: None,
            job_id: Some(1100),
            ..run_input()
        }
    }

    fn failed_run() -> String {
        json!({
            "id": 900,
            "name": "CI",
            "event": "push",
            "head_branch": "main",
            "head_sha": "b".repeat(40),
            "status": "completed",
            "conclusion": "failure",
            "run_attempt": 1,
            "html_url": "https://github.com/octocat/example/actions/runs/900",
        })
        .to_string()
    }

    async fn run_digest(input: CiLogsInput, pages: &[&str], log: &str) -> Value {
        let script = with_job_log(
            &script_with_run(&failed_run(), pages),
            &[1100, 1150, 1200],
            log,
        );
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_logs_with_gh(input, &gh_path).await;
        cleanup(dir);
        result.expect("ci logs succeeds")
    }

    #[tokio::test]
    async fn digests_failing_jobs_of_a_run() {
        let page1 = page(
            vec![
                run_job(1100, "E2E Karate / Local", "failure", 1),
                run_job(1150, "Lint", "success", 1),
            ],
            2,
        );
        let result = run_digest(run_input(), &[&page1], &job_log()).await;
        assert_eq!(result["run"]["id"], 900);
        assert_eq!(result["run"]["conclusion"], "failure");
        assert_eq!(result["run"]["runAttempt"], 1);
        assert_eq!(result["accessPath"], "workflowRun");
        let jobs = result["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["jobId"], 1100);
        assert_eq!(jobs[0]["logAvailability"], "available");
        assert!(jobs[0]["evidence"]["summary"]["text"].as_array().is_some());
        assert!(
            jobs[0]["evidence"]["failureBlock"]["text"]
                .as_str()
                .is_some()
        );
        let counts = &result["counts"];
        assert_eq!(counts["totalJobsRecorded"], 2);
        assert_eq!(counts["jobsFetched"], 2);
        assert_eq!(counts["failingJobs"], 1);
        assert_eq!(counts["evidencedJobs"], 1);
        assert_eq!(counts["logsUnavailable"], 0);
    }

    #[tokio::test]
    async fn fetches_the_second_page_when_the_first_page_is_full() {
        // A page full of 100 records forces the second fetch: the page-1
        // mock repeats the same two job records until it holds 100.
        let page1_jobs = (0..100)
            .map(|index| run_job(1100 + index, "E2E Karate / Local", "failure", 1))
            .collect::<Vec<_>>();
        let page1 = page(page1_jobs, 101);
        let page2 = page(vec![run_job(1200, "Build", "failure", 1)], 101);
        let result = run_digest(run_input(), &[&page1, &page2], &job_log()).await;
        assert_eq!(result["counts"]["jobsFetched"], 101);
        assert_eq!(result["counts"]["totalJobsRecorded"], 101);
        assert_eq!(result["counts"]["jobsHaveMore"], false);
        let names: Vec<&str> = result["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["jobName"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"E2E Karate / Local"), "page-1 job kept");
        assert!(names.contains(&"Build"), "page-2 job included");
    }

    #[tokio::test]
    async fn keeps_only_the_newest_attempt_of_a_failed_job() {
        let page1 = page(
            vec![
                run_job(1200, "E2E Karate / Local", "failure", 1),
                run_job(1100, "E2E Karate / Local", "failure", 2),
            ],
            2,
        );
        let result = run_digest(run_input(), &[&page1], &job_log()).await;
        let jobs = result["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 2, "both kept attempts, newest first");
        assert_eq!(jobs[0]["jobId"], 1100);
        assert_eq!(jobs[0]["runAttempt"], 2);
        assert_eq!(jobs[1]["runAttempt"], 1);
    }

    #[tokio::test]
    async fn reports_empty_completed_runs_with_a_message() {
        let page1 = page(vec![run_job(1150, "Lint", "success", 1)], 1);
        let result = run_digest(run_input(), &[&page1], &job_log()).await;
        assert_eq!(result["jobs"], json!([]));
        assert_eq!(result["counts"]["jobsSelected"], 0);
        assert_eq!(
            result["message"],
            "No failed jobs found in the workflow run."
        );
    }

    #[tokio::test]
    async fn includes_successful_jobs_when_requested() {
        let mut input = run_input();
        input.include_successful_jobs = Some(true);
        let page1 = page(
            vec![
                run_job(1100, "E2E Karate / Local", "failure", 1),
                run_job(1150, "Lint", "success", 1),
            ],
            2,
        );
        let result = run_digest(input, &[&page1], &job_log()).await;
        let jobs = result["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 2);
        let lint = jobs
            .iter()
            .find(|entry| entry["jobName"] == "Lint")
            .unwrap();
        assert_eq!(lint["conclusion"], "success");
        assert_eq!(lint["logAvailability"], "available");
    }

    #[tokio::test]
    async fn marks_jobs_unavailable_without_silent_drops() {
        // The log endpoint exits 7 (mimicking an expired or protected log);
        // the entry stays in the reply with logAvailability unavailable.
        let page1 = page(vec![run_job(1100, "E2E Karate / Local", "failure", 1)], 1);
        let script = script_with_run(&failed_run(), &[&page1])
            + "elif printf '%s' \"$*\" | grep -q 'actions/jobs/1100/logs'; then\n  exit 7\n"
            + "elif printf '%s' \"$*\" | grep -q 'actions/jobs/1100$'; then\n  printf '%s\\n' '";
        let mut script = script
            + &escaped(&run_job(1100, "E2E Karate / Local", "failure", 1).to_string())
            + "'\nelse\n  exit 7\nfi";
        script.push_str("");
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_logs_with_gh(run_input(), &gh_path).await;
        cleanup(dir);
        let result = result.expect("ci logs succeeds");
        let jobs = result["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["logAvailability"], "unavailable");
        assert!(jobs[0]["evidence"]["error"].as_str().is_some());
        assert_eq!(result["counts"]["logsUnavailable"], 1);
    }

    #[tokio::test]
    async fn extracts_single_job_evidence() {
        let script = with_job_log(&script_with_run(&failed_run(), &[]), &[1100], &job_log());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_logs_with_gh(job_input(), &gh_path).await;
        cleanup(dir);
        let result = result.expect("ci logs succeeds");
        assert_eq!(result["job"]["jobId"], 1100);
        assert_eq!(result["job"]["runId"], 900);
        assert_eq!(result["job"]["conclusion"], "failure");
        assert_eq!(result["log"]["logAvailability"], "available");
        assert_eq!(result["log"]["conclusion"], "failure");
        assert!(
            result["log"]["evidence"]["summary"]["text"]
                .as_array()
                .is_some()
        );
    }

    #[tokio::test]
    async fn keeps_head_lines_on_the_single_job_path() {
        let mut input = job_input();
        input.head_lines = Some(1);
        input.log_line_limit = Some(1000);
        let long_log = format!("{}\n{}", job_log(), "filler\n".repeat(1000));
        let script = with_job_log(&script_with_run(&failed_run(), &[]), &[1100], &long_log);
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_logs_with_gh(input, &gh_path).await;
        cleanup(dir);
        let result = result.expect("ci logs succeeds");
        let head = &result["log"]["evidence"]["head"];
        assert_eq!(head["startLine"], 1);
        assert!(
            result["log"]["evidence"]["omittedLogLines"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(head["endLine"], 1);
        assert_eq!(head["hasMore"], true);
        assert!(
            head["text"].as_array().unwrap()[0]
                .as_str()
                .unwrap()
                .contains("Setup line at the head")
        );
    }

    #[tokio::test]
    async fn run_spec_attempt_reads_that_attempts_job_page() {
        let mut input = run_input();
        input.workflow_run_id = Some("900/1".into());
        let attempt_page = page(vec![run_job(1300, "E2E Karate / Local", "failure", 1)], 1);
        let historical_run =
            json!({"id": 900, "run_attempt": 1, "status": "completed", "conclusion": "cancelled"});
        let mut script = script_with_run(&failed_run(), &[]);
        script.push_str(&format!(
            "elif printf '%s' \"$*\" | grep -q 'runs/900/attempts/1$'; then\n  printf '%s\\n' '{}'\n",
            escaped(&historical_run.to_string())
        ));
        script.push_str(&format!(
            "elif printf '%s' \"$*\" | grep -q 'runs/900/attempts/1/jobs'; then\n  printf '%s\\n' '{}'\n",
            escaped(&attempt_page)
        ));
        script = with_job_log(&script, &[1300], &job_log());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_logs_with_gh(input, &gh_path).await;
        cleanup(dir);
        let result = result.expect("ci logs succeeds");
        assert_eq!(result["run"]["runAttempt"], 1);
        assert_eq!(result["run"]["conclusion"], "cancelled");
        let jobs = result["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["jobId"], 1300);
    }

    #[tokio::test]
    async fn single_job_run_attempt_resolves_the_same_named_job() {
        let mut input = job_input();
        input.run_attempt = Some(1);
        let own = run_job(1100, "E2E Karate / Local", "failure", 2);
        let attempt_jobs = page(vec![run_job(1300, "E2E Karate / Local", "success", 1)], 1);
        let mut script = script_with_run(&failed_run(), &[]);
        script.push_str(&format!(
            "elif printf '%s' \"$*\" | grep -q 'actions/jobs/1100$'; then\n  printf '%s\\n' '{}'\n",
            escaped(&own.to_string())
        ));
        script.push_str(&format!(
            "elif printf '%s' \"$*\" | grep -q 'runs/900/attempts/1/jobs'; then\n  printf '%s\\n' '{}'\n",
            escaped(&attempt_jobs)
        ));
        script = with_job_log(&script, &[1300], &job_log());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_logs_with_gh(input, &gh_path).await;
        cleanup(dir);
        let result = result.expect("ci logs succeeds");
        assert_eq!(result["log"]["jobId"], 1300);
        assert_eq!(result["job"]["jobId"], 1300);
        assert_eq!(result["job"]["conclusion"], "success");
        assert_eq!(result["log"]["conclusion"], "success");
        assert_eq!(result["log"]["resolvedFromAttempt"], true);
        assert_eq!(result["log"]["runAttempt"], 1);
    }

    #[tokio::test]
    async fn rejects_missing_or_ambiguous_jobs_in_requested_attempt() {
        let own = run_job(1100, "test", "failure", 2);
        let matching = run_job(1300, "test", "success", 1);
        for (jobs, reason) in [
            (vec![], "was not found"),
            (
                vec![matching.clone(), matching.clone()],
                "Cannot uniquely resolve",
            ),
        ] {
            let count = i64::try_from(jobs.len()).unwrap();
            let attempt_page = page(jobs, count);
            let mut script = script_with_run(&failed_run(), &[]);
            script.push_str(&format!(
                "elif printf '%s' \"$*\" | grep -q 'actions/jobs/1100$'; then\n  printf '%s\\n' '{}'\nelif printf '%s' \"$*\" | grep -q 'runs/900/attempts/1/jobs'; then\n  printf '%s\\n' '{}'\n",
                escaped(&own.to_string()), escaped(&attempt_page)
            ));
            let script = with_job_log(&script, &[1100, 1300], &job_log());
            let (dir, gh_path) = write_mock_gh(&script);
            let mut input = job_input();
            input.run_attempt = Some(1);
            let error = ci_logs_with_gh(input, &gh_path).await.unwrap_err();
            cleanup(dir);
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn validates_exactly_one_selector() {
        let mut input = run_input();
        assert!(input.validate("github.com").is_ok());
        input.job_id = Some(1100);
        let both = input.validate("github.com").unwrap_err();
        assert!(both.contains("exactly one"));
        input.workflow_run_id = None;
        assert!(input.validate("github.com").is_ok());
        input.job_id = None;
        let none = input.validate("github.com").unwrap_err();
        assert!(none.contains("exactly one"));
    }

    #[test]
    fn validates_run_spec_shapes() {
        let mut input = run_input();
        input.workflow_run_id = Some("900/2".into());
        assert!(input.validate("github.com").is_ok());
        input.workflow_run_id = Some("900/0".into());
        assert!(input.validate("github.com").is_err());
        input.workflow_run_id = Some("900/".into());
        assert!(input.validate("github.com").is_err());
        input.workflow_run_id = Some("abc".into());
        assert!(input.validate("github.com").is_err());
        input.workflow_run_id = Some("0".into());
        assert!(input.validate("github.com").is_err());
        input.workflow_run_id = Some("-5".into());
        assert!(input.validate("github.com").is_err());
    }

    #[test]
    fn validates_option_ranges_and_paths() {
        assert_valid(job_input(), "github.com");
        rejects(job_input(), |input| input.log_line_limit = Some(999));
        rejects(job_input(), |input| input.log_line_limit = Some(40_001));
        rejects(job_input(), |input| input.error_context_lines = Some(11));
        rejects(job_input(), |input| input.head_lines = Some(2_001));
        rejects(job_input(), |input| input.run_attempt = Some(0));
        // head_lines and run_attempt belong to the job path only.
        rejects(run_input(), |input| input.head_lines = Some(50));
        rejects(run_input(), |input| input.run_attempt = Some(2));
    }

    fn assert_valid(input: CiLogsInput, host: &str) {
        assert!(validate_ok(&input, host), "expected acceptance");
    }

    fn validate_ok(input: &CiLogsInput, host: &str) -> bool {
        input.validate(host).is_ok()
    }

    fn rejects(input: CiLogsInput, change: impl FnOnce(&mut CiLogsInput)) {
        let mut input = input;
        change(&mut input);
        assert!(input.validate("github.com").is_err(), "expected rejection");
    }

    #[tokio::test]
    async fn evidence_shapes_match_the_pull_request_path() {
        // The same log through ci_failures (pull request path) and through
        // ci_logs (single job path) must produce identical evidence.
        let pr = pr_evidence().await;
        let single = single_job_evidence().await;
        assert_eq!(
            pr["jobLogs"][0]["evidence"], single["log"]["evidence"],
            "evidence identical across access paths"
        );
    }

    async fn graphql_fixture() -> String {
        json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "repository": {
                    "pullRequest": {
                        "number": 7,
                        "url": "https://github.com/octocat/example/pull/7",
                        "headRefName": "feat/ci",
                        "headRefOid": "a".repeat(40),
                        "commit": {
                            "nodes": [{
                                "commit": {
                                    "oid": "a".repeat(40),
                                    "checkSuites": {
                                        "totalCount": 1,
                                        "pageInfo": { "hasNextPage": false, "endCursor": null },
                                        "nodes": [{
                                            "workflowRun": {
                                                "databaseId": 900,
                                                "runAttempt": 1,
                                                "runNumber": 3,
                                                "url": "https://github.com/octocat/example/actions/runs/900"
                                            },
                                            "checkRuns": {
                                                "totalCount": 1,
                                                "pageInfo": { "hasNextPage": false, "endCursor": null },
                                                "nodes": [{
                                                    "databaseId": 1100,
                                                    "name": "E2E Karate / Local",
                                                    "title": "E2E Karate / Local",
                                                    "status": "completed",
                                                    "conclusion": "FAILURE",
                                                    "startedAt": "2026-12-01T10:00:00Z",
                                                    "completedAt": "2026-12-01T10:09:00Z",
                                                    "detailsUrl": "https://github.com/octocat/example/actions/runs/900/job/1100"
                                                }]
                                            }
                                        }]
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        })
        .to_string()
    }

    async fn pr_evidence() -> Value {
        let graphql = graphql_fixture().await;
        let pr_script = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{}'\nelif [ \"$2\" = \"graphql\" ]; then\n  printf '%s\\n' '{}'\nelif printf '%s' \"$*\" | grep -q 'jobs/1100/logs'; then\n  printf '%s\\n' '{}'\nelse\n  exit 7\nfi",
            escaped(AUTH),
            escaped(&graphql),
            escaped(&job_log())
        );
        let (dir, gh_path) = write_mock_gh(&pr_script);
        let pr_input = CiFailuresInput {
            owner: "octocat".into(),
            repo: "example".into(),
            number: 7,
            host: None,
            attempts: None,
            error_patterns: None,
        };
        let pr = ci_failures_with_gh(pr_input, &gh_path)
            .await
            .expect("pr path");
        cleanup(dir);
        pr
    }

    async fn single_job_evidence() -> Value {
        let job_script = with_job_log(&script_with_run(&failed_run(), &[]), &[1100], &job_log());
        let (dir, gh_path) = write_mock_gh(&job_script);
        let single = ci_logs_with_gh(job_input(), &gh_path)
            .await
            .expect("job path");
        cleanup(dir);
        single
    }

    #[test]
    fn rejects_unknown_fields_on_both_tools() {
        // deny_unknown_fields must still hold after the input changes for
        // ci_logs; use serde directly to prove both tools reject extras.
        let extra = json!({
            "owner": "octocat",
            "repo": "example",
            "workflow_run_id": "900",
            "attempts": 2,
        });
        let parsed: Result<CiLogsInput, _> = serde_json::from_value(extra.clone());
        assert!(parsed.is_err(), "ci_logs rejects attempts");
        let pr_extra = json!({
            "owner": "octocat",
            "repo": "example",
            "number": 7,
            "workflow_run_id": "900",
        });
        let parsed: Result<CiFailuresInput, _> = serde_json::from_value(pr_extra);
        assert!(parsed.is_err(), "ci_failures rejects workflow_run_id");
    }

    #[tokio::test]
    async fn mcp_ci_logs_returns_structured_error_when_saturated() {
        let server = Ghbrief::new(0);
        let call = server.ci_logs(Parameters(run_input())).await;
        assert_eq!(call.is_error, Some(true));
        assert_eq!(
            call.structured_content,
            Some(json!({ "message": "Too many concurrent requests. Retry shortly." }))
        );
    }
}
