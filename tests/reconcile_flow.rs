#![recursion_limit = "256"]

#[cfg(unix)]
mod unix_reconcile_tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use ghbrief::{
        Ghbrief,
        reconcile::{ReconcileInput, reconcile_verdict_with_gh},
    };
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, json};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_mock_gh(script_body: &str) -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ghbrief_reconcile_{}_{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let script = dir.join("gh");
        fs::write(&script, format!("#!/bin/sh\nset -eu\n{script_body}\n"))
            .expect("write mock gh script");
        let mut perms = fs::metadata(&script).expect("stat mock gh").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod mock gh");
        (dir, script)
    }

    fn base_input() -> ReconcileInput {
        ReconcileInput {
            owner: "octocat".into(),
            repo: "example".into(),
            number: 15,
            expected_login: "reviewer-user".into(),
            host: None,
            status_reaction: Some("+1".into()),
            minimize_comment_ids: Some(vec!["IC_own".into(), "IC_other".into()]),
            unminimize_comment_ids: Some(vec!["IC_abuse".into()]),
        }
    }

    #[test]
    fn validate_checks_reactions_and_disjoint_comment_ids() {
        let mut bad_reaction = base_input();
        bad_reaction.status_reaction = Some("rocket".into());
        assert!(bad_reaction.validate("github.com").is_err());

        let mut overlap = base_input();
        overlap.minimize_comment_ids = Some(vec!["IC_same".into()]);
        overlap.unminimize_comment_ids = Some(vec!["IC_same".into()]);
        assert!(overlap.validate("github.com").is_err());
    }

    fn inspect_fixture() -> Value {
        json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "repository": {
                    "issueOrPullRequest": {
                        "__typename": "PullRequest",
                        "id": "PR_15",
                        "url": "https://github.com/octocat/example/pull/15",
                        "reactionGroups": [
                            { "content": "EYES", "viewerHasReacted": true },
                            { "content": "THUMBS_UP", "viewerHasReacted": false },
                            { "content": "HEART", "viewerHasReacted": true }
                        ]
                    }
                },
                "nodes": [
                    {
                        "__typename": "IssueComment",
                        "id": "IC_own",
                        "url": "https://github.com/octocat/example/pull/15#issuecomment-1",
                        "author": { "login": "reviewer-user" },
                        "isMinimized": false,
                        "minimizedReason": null,
                        "viewerCanMinimize": true,
                        "issue": { "number": 15, "repository": { "nameWithOwner": "octocat/example" } }
                    },
                    {
                        "__typename": "IssueComment",
                        "id": "IC_other",
                        "url": "https://github.com/octocat/example/pull/15#issuecomment-2",
                        "author": { "login": "someone-else" },
                        "isMinimized": false,
                        "minimizedReason": null,
                        "viewerCanMinimize": true,
                        "issue": { "number": 15, "repository": { "nameWithOwner": "octocat/example" } }
                    },
                    {
                        "__typename": "IssueComment",
                        "id": "IC_abuse",
                        "url": "https://github.com/octocat/example/pull/15#issuecomment-3",
                        "author": { "login": "reviewer-user" },
                        "isMinimized": true,
                        "minimizedReason": "abuse",
                        "viewerCanMinimize": true,
                        "issue": { "number": 15, "repository": { "nameWithOwner": "octocat/example" } }
                    }
                ]
            }
        })
    }

    #[tokio::test]
    async fn syncs_status_reaction_and_guards_comment_minimization() {
        let auth = json!({
            "hosts": { "github.com": [{ "active": true, "login": "reviewer-user" }] }
        });
        let inspect = inspect_fixture();
        let min_ok = json!({
            "data": { "minimizeComment": { "minimizedComment": { "isMinimized": true, "minimizedReason": "outdated" } } }
        });
        let add_ok =
            json!({ "data": { "addReaction": { "reaction": { "content": "THUMBS_UP" } } } });
        let remove_ok =
            json!({ "data": { "removeReaction": { "reaction": { "content": "EYES" } } } });

        let script = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelse\n  case \"$*\" in\n    *issueOrPullRequest*) printf '%s\\n' '{inspect}' ;;\n    *minimizeComment*) printf '%s\\n' '{min_ok}' ;;\n    *addReaction*) printf '%s\\n' '{add_ok}' ;;\n    *removeReaction*) printf '%s\\n' '{remove_ok}' ;;\n    *) exit 9 ;;\n  esac\nfi"
        );

        let (dir, gh_path) = write_mock_gh(&script);
        let res = reconcile_verdict_with_gh(base_input(), &gh_path)
            .await
            .expect("reconcile succeeds");
        let _ = fs::remove_dir_all(dir);

        assert_eq!(res["reactions"]["status"], "synced");
        assert_eq!(res["reactions"]["added"], "THUMBS_UP");
        assert_eq!(res["reactions"]["removed"], json!(["EYES"]));

        let minimized = res["minimized"].as_array().unwrap();
        assert_eq!(minimized[0]["status"], "minimized");
        assert_eq!(minimized[1]["status"], "skipped");
        assert_eq!(minimized[1]["reason"], "not_authored_by_viewer");

        let unminimized = res["unminimized"].as_array().unwrap();
        assert_eq!(unminimized[0]["status"], "skipped");
        assert_eq!(unminimized[0]["reason"], "non_outdated_moderation_reason");
    }

    #[tokio::test]
    async fn reports_successful_add_when_removing_the_old_reaction_fails() {
        let output = reconcile_reaction_fixture(true).await;
        let outcome = &output["reactions"];
        assert_eq!(outcome["status"], "partial");
        assert_eq!(outcome["added"], "THUMBS_UP");
        assert_eq!(outcome["removed"], json!([]));
        assert_eq!(outcome["changes"][0]["status"], "applied");
        assert_eq!(outcome["changes"][1]["status"], "failed");
    }

    #[tokio::test]
    async fn preserves_old_reactions_when_adding_the_new_reaction_fails() {
        let output = reconcile_reaction_fixture(false).await;
        let outcome = &output["reactions"];
        assert_eq!(outcome["status"], "failed");
        assert!(output["message"].is_string());
        assert_eq!(output["minimized"], json!([]));
        assert!(outcome["added"].is_null());
        assert_eq!(outcome["removed"], json!([]));
        assert_eq!(outcome["changes"][0]["status"], "failed");
        assert_eq!(outcome["changes"][1]["status"], "skipped");
    }

    #[tokio::test]
    async fn restores_outdated_comments_with_the_unminimize_permission() {
        let mut inspect = inspect_fixture();
        let comment = &mut inspect["data"]["nodes"][2];
        comment["minimizedReason"] = json!("outdated");
        comment["viewerCanMinimize"] = json!(false);
        comment["viewerCanUnminimize"] = json!(true);
        let result = json!({
            "data": { "unminimizeComment": { "unminimizedComment": { "isMinimized": false } } }
        });
        let script = mutation_script(&inspect, &format!("printf '%s\\n' '{result}'"));
        let mut input = base_input();
        input.status_reaction = None;
        input.minimize_comment_ids = None;
        let result = run_reconcile_fixture(input, &script).await;
        assert_eq!(result["unminimized"][0]["status"], "unminimized");
    }

    async fn reconcile_reaction_fixture(add_succeeds: bool) -> Value {
        let add_result = if add_succeeds {
            let response =
                json!({ "data": { "addReaction": { "reaction": { "content": "THUMBS_UP" } } } });
            format!("printf '%s\\n' '{response}'")
        } else {
            "exit 1".into()
        };
        let script = mutation_script(&inspect_fixture(), &add_result);
        let mut input = base_input();
        input.minimize_comment_ids = Some(vec!["IC_own".into()]);
        input.unminimize_comment_ids = None;
        run_reconcile_fixture(input, &script).await
    }

    fn mutation_script(inspect: &Value, response: &str) -> String {
        let auth = json!({
            "hosts": { "github.com": [{ "active": true, "login": "reviewer-user" }] }
        });
        format!(
            "if [ \"$1\" = auth ]; then\n  printf '%s\\n' '{auth}'\nelse\n  case \"$*\" in\n    *issueOrPullRequest*) printf '%s\\n' '{inspect}' ;;\n    *addReaction*|*unminimizeComment*) {response} ;;\n    *) exit 9 ;;\n  esac\nfi"
        )
    }

    async fn run_reconcile_fixture(input: ReconcileInput, script: &str) -> Value {
        let (dir, gh_path) = write_mock_gh(script);
        let output = reconcile_verdict_with_gh(input, &gh_path).await;
        let _ = fs::remove_dir_all(dir);
        output.expect("reconcile returns per-operation results")
    }

    #[tokio::test]
    async fn blocks_all_writes_when_active_account_differs_from_expected_login() {
        let auth = json!({
            "hosts": { "github.com": [{ "active": true, "login": "wrong-account" }] }
        });
        let script = format!("printf '%s\\n' '{auth}'");
        let (dir, gh_path) = write_mock_gh(&script);
        let err = reconcile_verdict_with_gh(base_input(), &gh_path)
            .await
            .unwrap_err();
        let _ = fs::remove_dir_all(dir);
        assert!(err.contains("does not match expected_login"));
    }

    #[tokio::test]
    async fn mcp_reconcile_returns_structured_error_when_saturated() {
        let server = Ghbrief::new(0);
        let call = server.verdict_reconcile(Parameters(base_input())).await;
        assert_eq!(call.is_error, Some(true));
    }
}
