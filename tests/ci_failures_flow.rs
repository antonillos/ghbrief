#![recursion_limit = "256"]

#[cfg(unix)]
mod unix_ci_tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use ghbrief::{
        Ghbrief,
        ci::{CiFailuresInput, ci_failures_with_gh},
    };
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, json};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_mock_gh(script_body: &str) -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ghbrief_ci_{}_{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let script = dir.join("gh");
        fs::write(&script, format!("#!/bin/sh\nset -eu\n{script_body}\n"))
            .expect("write mock gh script");
        let mut perms = fs::metadata(&script).expect("stat mock gh").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod mock gh");
        (dir, script)
    }

    fn base_input() -> CiFailuresInput {
        CiFailuresInput {
            owner: "octocat".into(),
            repo: "example".into(),
            number: 7,
            host: None,
            attempts: None,
            error_patterns: None,
        }
    }

    fn graphql_reply() -> String {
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
                                        "totalCount": 2,
                                        "pageInfo": { "hasNextPage": false, "endCursor": null },
                                        "nodes": [
                                            suite_node(101, "E2E Karate / Local", "FAILURE"),
                                            suite_node(102, "Lint", "SUCCESS")
                                        ]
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

    fn suite_node(run_id: i64, job_name: &str, conclusion: &str) -> Value {
        json!({
            "workflowRun": {
                "databaseId": run_id,
                "runAttempt": 1,
                "runNumber": 3,
                "url": format!("https://example/run/{run_id}")
            },
            "checkRuns": {
                "totalCount": 1,
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [{
                    "databaseId": run_id + 1000,
                    "name": job_name,
                    "title": job_name,
                    "status": "completed",
                    "conclusion": conclusion,
                    "startedAt": "2026-11-30T20:16:58Z",
                    "completedAt": "2026-11-30T20:28:42Z",
                    "detailsUrl": format!("https://example/job/{}", run_id + 1000)
                }]
            }
        })
    }

    fn job_log() -> String {
        [
            "\u{feff}2026-11-30T20:16:58.1902812Z Current runner version: '2.338.2'",
            "2026-11-30T20:21:57.6206774Z Cannot decode Avro fixture a/x.json: Expected field name not found: plan_target_date",
            "2026-11-30T20:28:42.1924695Z >>> failed features:",
            "2026-11-30T20:28:42.1925416Z Cannot decode Avro fixture a/x.json: Expected field name not found: plan_target_date",
            "2026-11-30T20:28:42.1926276Z classpath:features/general-quality-plan-v2/stories-smoke.feature:90",
            "2026-11-30T20:28:42.1926769Z <<<",
            "2026-11-30T20:28:42.1923185Z features:    35 | skipped:   11 | efficiency: 0.98",
            "2026-11-30T20:28:42.1923825Z scenarios:  620 | passed:   619 | failed: 1",
            "##[error]Process completed with exit code 1.",
        ]
        .join("\n")
    }

    fn exception_log() -> String {
        [
            "\u{feff}2026-11-30T20:28:40.0000001Z org.example.RetryExhaustedException: giving up after 3 attempts on consumer lag of icifqaproc-iop-global-station-lag-consumer-group-v2",
            "2026-11-30T20:28:40.0000002Z \tat org.example.Dispatcher.run(Dispatcher.java:88)",
            "2026-11-30T20:28:40.0000003Z java.base/java.net.SocketTimeoutException: Read timed out",
            "2026-11-30T20:28:40.0000004Z \tat java.base/sun.nio.ch.NioSocketImpl.timedRead(NioSocketImpl.java:288)",
            "2026-11-30T20:28:42.1923185Z features:    35 | skipped:   11 | efficiency: 0.98",
        ]
        .join("\n")
    }

    fn mock_script(gql: &str, log: &str) -> String {
        format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelif [ \"$1\" = \"api\" ] && [ \"$2\" = \"graphql\" ]; then\n  printf '%s\\n' '{gql}'\nelif [ \"$1\" = \"api\" ]; then\n  printf '%s\\n' '{log}'\nelse\n  exit 9\nfi",
            auth = json!({ "hosts": { "github.com": [ { "active": true, "login": "reviewer-user" } ] } })
                .to_string()
                .replace('\'', "'\\''"),
            gql = gql.replace('\'', "'\\''"),
            log = log.replace('\'', "'\\''"),
        )
    }

    fn aggregate_payload() -> Value {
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
                                            "conclusion": "FAILURE",
                                            "workflowRun": null,
                                            "checkRuns": {
                                                "totalCount": 1,
                                                "pageInfo": { "hasNextPage": false, "endCursor": null },
                                                "nodes": [{
                                                    "databaseId": 5000,
                                                    "name": "code-QA-e2e-karate-local",
                                                    "title": "code-QA-e2e-karate-local",
                                                    "status": "COMPLETED",
                                                    "conclusion": "FAILURE",
                                                    "startedAt": "2026-12-01T16:29:04Z",
                                                    "completedAt": "2026-12-01T16:46:42Z",
                                                    "detailsUrl": "https://github.com/octocat/example/actions/runs/900"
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
    }

    #[tokio::test]
    async fn resolves_aggregate_failures_via_details_url_fallback() {
        // An aggregate check (suite without a workflow run) carries the
        // underlying run id in its details URL: job log 404s, then the run
        // listing resolves the real failing job whose log downloads.
        let aggregate = aggregate_payload().to_string();
        let auth = r#"{"hosts":{"github.com":[{"active":true,"login":"reviewer-user"}]}}"#;
        let run_jobs = json!({
            "jobs": [
                { "id": 9100, "name": "Preconditions", "conclusion": "success" },
                { "id": 9200, "name": "E2E Karate / Local", "conclusion": "failure" }
            ]
        })
        .to_string();
        let script = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelif [ \"$1\" = \"api\" ] && [ \"$2\" = \"graphql\" ]; then\n  printf '%s\\n' '{gql}'\nelif printf '%s' \"$*\" | grep -q 'runs/900/jobs'; then\n  printf '%s\\n' '{jobs}'\nelif printf '%s' \"$*\" | grep -q 'jobs/5000/logs'; then\n  exit 4\nelse\n  printf '%s\\n' '{log}'\nfi",
            auth = auth,
            gql = aggregate.replace('\'', "'\\''"),
            jobs = run_jobs.replace('\'', "'\\''"),
            log = job_log().replace('\'', "'\\''"),
        );
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_failures_with_gh(base_input(), &gh_path)
            .await
            .expect("ci failures succeeds");
        let _ = fs::remove_dir_all(dir);

        let entry = &result["jobLogs"][0];
        assert_eq!(entry["logAvailability"], "available");
        assert_eq!(entry["resolvedFromDetailsUrl"], 900);
        let evidence = &entry["evidence"];
        assert!(evidence["summary"]["text"].as_array().is_some());
        assert!(evidence["failureBlock"]["text"].as_str().is_some());
        assert!(!evidence["errorMatches"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn captures_full_exception_blocks_with_stacks() {
        let script = mock_script(&graphql_reply(), &exception_log());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_failures_with_gh(base_input(), &gh_path)
            .await
            .expect("ci failures succeeds");
        let _ = fs::remove_dir_all(dir);

        let exceptions = result["jobLogs"][0]["evidence"]["exceptions"]
            .as_array()
            .expect("exceptions array");
        assert_eq!(exceptions.len(), 2);
        let first = exceptions[0]["text"].as_str().unwrap();
        assert!(first.starts_with("org.example.RetryExhaustedException: giving up"));
        assert!(first.contains("icifqaproc-iop-global-station-lag-consumer-group-v2"));
        assert!(first.ends_with("Dispatcher.run(Dispatcher.java:88)"));
        let second = &exceptions[1];
        assert_eq!(second["startLine"], 3);
        assert!(second["text"].as_str().unwrap().contains("Read timed out"));
    }

    #[tokio::test]
    async fn emits_no_exception_blocks_without_matching_headers() {
        let script = mock_script(&graphql_reply(), &job_log());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_failures_with_gh(base_input(), &gh_path)
            .await
            .expect("ci failures succeeds");
        let _ = fs::remove_dir_all(dir);

        assert_eq!(result["jobLogs"][0]["evidence"]["exceptions"], json!([]));
    }

    #[tokio::test]
    async fn extracts_summary_failure_block_and_error_matches() {
        let script = mock_script(&graphql_reply(), &job_log());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_failures_with_gh(base_input(), &gh_path)
            .await
            .expect("ci failures succeeds");
        let _ = fs::remove_dir_all(dir);

        let failing = result["failingJobs"].as_array().unwrap();
        assert_eq!(failing.len(), 1);
        assert_eq!(failing[0]["name"], "E2E Karate / Local");
        assert_eq!(failing[0]["conclusion"], "FAILURE");
        assert_eq!(failing[0]["workflowRunId"], 101);

        let evidence = &result["jobLogs"][0]["evidence"];
        let summary_text = evidence["summary"]["text"].as_array().unwrap();
        assert_eq!(
            summary_text[1],
            "scenarios:  620 | passed:   619 | failed: 1"
        );

        let block = &evidence["failureBlock"];
        assert_eq!(block["marker"], "failed features:");
        let text = block["text"].as_str().unwrap();
        assert!(text.contains("Cannot decode Avro fixture"));
        assert!(text.contains("<<<"));

        let matches = evidence["errorMatches"].as_array().unwrap();
        assert!(!matches.is_empty());
        assert!(matches.iter().all(|m| m["matched"].as_str().is_some()));
    }

    #[tokio::test]
    async fn running_retry_supersedes_a_failed_attempt() {
        let mut response: Value = serde_json::from_str(&graphql_reply()).unwrap();
        let failed = suite_node(101, "test", "FAILURE");
        let mut running = failed.clone();
        running["workflowRun"]["runAttempt"] = json!(2);
        let check = &mut running["checkRuns"]["nodes"][0];
        check["status"] = json!("IN_PROGRESS");
        check["conclusion"] = Value::Null;
        check["completedAt"] = Value::Null;
        response["data"]["repository"]["pullRequest"]["commit"]["nodes"][0]["commit"]["checkSuites"]
            ["nodes"] = json!([failed, running]);
        let result = run_ci_fixture(&response.to_string(), "").await;
        assert_eq!(result["failingJobs"], json!([]));
        assert!(result["jobLogs"].is_null());
    }

    #[tokio::test]
    async fn keeps_same_named_jobs_from_distinct_workflows_separate() {
        let mut response: Value = serde_json::from_str(&graphql_reply()).unwrap();
        let suites = &mut response["data"]["repository"]["pullRequest"]["commit"]["nodes"][0]["commit"]
            ["checkSuites"]["nodes"];
        let mut failed = suite_node(101, "test", "FAILURE");
        failed["workflowRun"]["workflow"] = json!({ "id": "WF_build" });
        let mut passed = suite_node(102, "test", "SUCCESS");
        passed["workflowRun"]["workflow"] = json!({ "id": "WF_lint" });
        passed["checkRuns"]["nodes"][0]["completedAt"] = json!("2026-11-30T20:30:00Z");
        *suites = json!([failed, passed]);
        let result = run_ci_fixture(&response.to_string(), "").await;
        assert_eq!(result["failingJobs"].as_array().unwrap().len(), 1);
        assert_eq!(result["failingJobs"][0]["workflowId"], "WF_build");
        assert_eq!(result["failingJobs"][0]["conclusion"], "FAILURE");
    }

    #[tokio::test]
    async fn keeps_distinct_suites_separate_when_workflow_identity_is_missing() {
        let mut response: Value = serde_json::from_str(&graphql_reply()).unwrap();
        let suites = &mut response["data"]["repository"]["pullRequest"]["commit"]["nodes"][0]["commit"]
            ["checkSuites"]["nodes"];
        let mut failed = suite_node(101, "test", "FAILURE");
        failed["id"] = json!("CS_build");
        failed["app"] = json!({ "id": "APP_actions" });
        let mut passed = suite_node(102, "test", "SUCCESS");
        passed["id"] = json!("CS_lint");
        passed["app"] = json!({ "id": "APP_actions" });
        passed["checkRuns"]["nodes"][0]["completedAt"] = json!("2026-11-30T20:30:00Z");
        *suites = json!([failed, passed]);
        let result = run_ci_fixture(&response.to_string(), "").await;
        assert_eq!(result["failingJobs"].as_array().unwrap().len(), 1);
        assert_eq!(result["failingJobs"][0]["checkSuiteId"], "CS_build");
    }

    #[tokio::test]
    async fn reports_partial_check_coverage_when_a_suite_has_more_runs() {
        let mut response: Value = serde_json::from_str(&graphql_reply()).unwrap();
        let suites = &mut response["data"]["repository"]["pullRequest"]["commit"]["nodes"][0]["commit"]
            ["checkSuites"]["nodes"];
        let mut passed = suite_node(101, "test", "SUCCESS");
        passed["checkRuns"]["pageInfo"] = json!({ "hasNextPage": true, "endCursor": "MORE" });
        *suites = json!([passed]);
        let result = run_ci_fixture(&response.to_string(), "").await;
        assert_eq!(result["failingJobs"], json!([]));
        assert_eq!(result["hasMoreSuites"], false);
        assert_eq!(result["hasMoreCheckRuns"], true);
        assert!(result["message"].as_str().unwrap().contains("Some checks"));
    }

    #[tokio::test]
    async fn reports_the_summary_from_the_tail_with_original_line_numbers() {
        let log = format!("{}features: 1\nscenarios: 1", "progress\n".repeat(40_001));
        let result = run_ci_fixture(&graphql_reply(), &log).await;
        let evidence = &result["jobLogs"][0]["evidence"];
        assert_eq!(
            evidence["summary"]["text"],
            json!(["features: 1", "scenarios: 1"])
        );
        assert_eq!(evidence["summary"]["lineNumber"], 40_003);
        assert_eq!(evidence["omittedLogLines"], 3);
    }

    #[tokio::test]
    async fn clips_multibyte_failure_evidence_within_the_byte_budget() {
        let log = format!(">>> failed features:\n{}\n<<<\n", "界".repeat(5000));
        let result = run_ci_fixture(&graphql_reply(), &log).await;
        let block = &result["jobLogs"][0]["evidence"]["failureBlock"];
        let clipped = block["text"].as_str().unwrap();
        assert!(clipped.ends_with("... (truncated)"));
        assert!(clipped.len() <= 12_000);
        assert_eq!(block["endLine"], 3);
    }

    #[test]
    fn strips_actions_timestamps_and_preserves_digit_led_log_messages() {
        use ghbrief::gh::log_body;

        assert_eq!(log_body("2026-11-30T20:28:42Z café"), "café");
        assert_eq!(log_body("\u{feff}2026-11-30T20:28:42.12Z "), "");
        let message = "1 étape terminée avec succès, sans incident";
        assert_eq!(log_body(message), message);
    }

    async fn run_ci_fixture(graphql: &str, log: &str) -> Value {
        let script = mock_script(graphql, log);
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_failures_with_gh(base_input(), &gh_path).await;
        let _ = fs::remove_dir_all(dir);
        result.expect("CI bundle")
    }

    #[tokio::test]
    async fn reports_no_failures_when_all_checks_pass() {
        let all_green = json!({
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
                                        "nodes": [suite_node(201, "Lint", "SUCCESS")]
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        })
        .to_string();
        let script = mock_script(&all_green, &job_log());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = ci_failures_with_gh(base_input(), &gh_path)
            .await
            .expect("ci failures succeeds");
        let _ = fs::remove_dir_all(dir);

        assert_eq!(result["failingJobs"], json!([]));
        assert!(result["message"].as_str().is_some());
        assert!(result["jobLogs"].is_null());
    }

    #[tokio::test]
    async fn honors_error_patterns_and_attempt_limit() {
        let script = mock_script(&graphql_reply(), &job_log());
        let (dir, gh_path) = write_mock_gh(&script);
        let mut input = base_input();
        input.attempts = Some(0);
        assert!(input.validate("github.com").is_err());
        input.attempts = Some(11);
        assert!(input.validate("github.com").is_err());
        input.attempts = None;
        input.error_patterns = Some(vec!["plan_target_date".into()]);
        let result = ci_failures_with_gh(input, &gh_path)
            .await
            .expect("ci failures succeeds");
        let _ = fs::remove_dir_all(dir);

        let matches = result["jobLogs"][0]["evidence"]["errorMatches"]
            .as_array()
            .unwrap()
            .to_vec();
        assert!(matches.iter().all(|m| m["matched"] == "plan_target_date"));
        assert_eq!(matches.len(), 2);
        for entry in &matches {
            let context = entry["context"].as_array().unwrap();
            assert!(context.len() >= 3 || matches.len() == 1);
        }
    }

    #[tokio::test]
    async fn mcp_ci_failures_returns_structured_error_when_saturated() {
        let server = Ghbrief::new(0);
        let call = server.ci_failures(Parameters(base_input())).await;
        assert_eq!(call.is_error, Some(true));
        assert_eq!(
            call.structured_content,
            Some(json!({ "message": "Too many concurrent requests. Retry shortly." }))
        );
    }

    #[test]
    fn validate_rejects_bad_inputs() {
        let mut bad = base_input();
        bad.owner = "../bad".into();
        assert!(bad.validate("github.com").is_err());

        let mut empty_patterns = base_input();
        empty_patterns.error_patterns = Some(vec![]);
        assert!(empty_patterns.validate("github.com").is_err());

        let mut blank_pattern = base_input();
        blank_pattern.error_patterns = Some(vec!["   ".into()]);
        assert!(blank_pattern.validate("github.com").is_err());
    }
}
