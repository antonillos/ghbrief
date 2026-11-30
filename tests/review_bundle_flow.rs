#![recursion_limit = "256"]

#[cfg(unix)]
mod unix_cli_tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use ghbrief::{
        Ghbrief,
        review::{ReviewInput, review_bundle_with_gh},
    };
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, json};

    const HEAD_SHA: &str = "1111111111111111111111111111111111111111";
    const BASE_SHA: &str = "2222222222222222222222222222222222222222";
    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_mock_gh(script_body: &str) -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ghbrief_test_{}_{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let script = dir.join("gh");
        fs::write(&script, format!("#!/bin/sh\nset -eu\n{script_body}\n"))
            .expect("write mock gh script");
        let mut perms = fs::metadata(&script).expect("stat mock gh").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod mock gh");
        (dir, script)
    }

    fn base_input() -> ReviewInput {
        ReviewInput {
            owner: "octocat".into(),
            repo: "example".into(),
            number: 7,
            host: None,
            threads_cursor: None,
            checks_cursor: None,
            issues_cursor: None,
            comments_cursor: None,
            expected_head_sha: None,
        }
    }

    fn sample_comments_fixture() -> Value {
        json!({
            "nodes": [
                {
                    "id": "IC_1",
                    "url": "https://github.com/octocat/example/pull/7#issuecomment-1",
                    "author": { "__typename": "User", "login": "reviewer-user" },
                    "body": "/deploy-preview",
                    "isMinimized": false,
                    "minimizedReason": null,
                    "viewerCanMinimize": true
                },
                {
                    "id": "IC_2",
                    "url": "https://github.com/octocat/example/pull/7#issuecomment-2",
                    "author": { "__typename": "Bot", "login": "chatops-helper" },
                    "body": "Reply to <a href=\"https://github.com/octocat/example/pull/7#issuecomment-1\">cmd</a>",
                    "isMinimized": false,
                    "minimizedReason": null,
                    "viewerCanMinimize": false
                },
                {
                    "id": "IC_3",
                    "url": "https://github.com/octocat/example/pull/7#issuecomment-3",
                    "author": { "__typename": "User", "login": "author-user" },
                    "body": "> Prior finding\n\nUpdated in latest commit.",
                    "isMinimized": false,
                    "minimizedReason": null,
                    "viewerCanMinimize": false
                }
            ],
            "pageInfo": { "hasPreviousPage": false, "startCursor": null }
        })
    }

    fn sample_threads_fixture() -> Value {
        json!({
            "nodes": [
                {
                    "id": "PRRT_resolved",
                    "path": "src/lib.rs",
                    "line": 10,
                    "originalLine": 10,
                    "isResolved": true,
                    "isOutdated": false,
                    "comments": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } }
                },
                {
                    "id": "PRRT_open",
                    "path": "src/lib.rs",
                    "line": 24,
                    "originalLine": 22,
                    "isResolved": false,
                    "isOutdated": false,
                    "comments": {
                        "nodes": [{
                            "databaseId": 101,
                            "url": "https://github.com/octocat/example/pull/7#discussion_r101",
                            "author": { "login": "reviewer-user" },
                            "body": "[major] Check error propagation.",
                            "createdAt": "2026-11-30T11:00:00Z"
                        }],
                        "pageInfo": { "hasNextPage": false, "endCursor": null }
                    }
                }
            ],
            "pageInfo": { "hasNextPage": false, "endCursor": null }
        })
    }

    fn sample_head_fixture() -> Value {
        json!({
            "nodes": [{
                "commit": {
                    "oid": HEAD_SHA,
                    "statusCheckRollup": {
                        "state": "FAILURE",
                        "contexts": {
                            "nodes": [
                                { "__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://example.com/1" },
                                { "__typename": "CheckRun", "name": "e2e", "status": "COMPLETED", "conclusion": "FAILURE", "detailsUrl": "https://example.com/2" }
                            ],
                            "pageInfo": { "hasNextPage": false, "endCursor": null }
                        }
                    }
                }
            }]
        })
    }

    fn sample_graphql_fixture() -> Value {
        json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "repository": {
                    "pullRequest": {
                        "number": 7,
                        "title": "Add caching layer",
                        "body": "Closes #3",
                        "url": "https://github.com/octocat/example/pull/7",
                        "state": "OPEN",
                        "isDraft": false,
                        "mergeable": "MERGEABLE",
                        "reviewDecision": "REVIEW_REQUIRED",
                        "author": { "login": "author-user" },
                        "viewerReactions": [{ "content": "EYES", "viewerHasReacted": true }],
                        "baseRefName": "main",
                        "baseRefOid": BASE_SHA,
                        "headRefName": "feat/cache",
                        "headRefOid": HEAD_SHA,
                        "baseRef": { "target": { "oid": BASE_SHA } },
                        "copilotReview": { "nodes": [{ "author": { "login": "copilot-pull-request-reviewer" }, "state": "COMMENTED", "submittedAt": "2026-11-30T10:00:00Z", "url": "https://github.com/octocat/example/pull/7#pullrequestreview-1", "body": "Older review", "commit": { "oid": HEAD_SHA } }] },
                        "copilotBotReview": { "nodes": [{ "author": { "login": "copilot-pull-request-reviewer[bot]" }, "state": "COMMENTED", "submittedAt": "2026-11-30T12:00:00Z", "url": "https://github.com/octocat/example/pull/7#pullrequestreview-2", "body": "Newer review", "commit": { "oid": HEAD_SHA } }] },
                        "viewerComments": sample_comments_fixture(),
                        "viewerReview": { "nodes": [{ "state": "COMMENTED", "submittedAt": "2026-11-30T11:00:00Z", "url": "https://github.com/octocat/example/pull/7#pullrequestreview-10", "commit": { "oid": HEAD_SHA } }] },
                        "closingIssuesReferences": { "nodes": [{ "number": 3, "url": "https://github.com/octocat/example/issues/3", "state": "OPEN" }], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "reviewThreads": sample_threads_fixture(),
                        "head": sample_head_fixture()
                    }
                }
            }
        })
    }

    #[tokio::test]
    async fn initial_page_assembles_bundle_filters_noise_and_picks_latest_copilot_review() {
        let auth = json!({
            "hosts": { "github.com": [{ "active": true, "login": "reviewer-user" }] }
        });
        let gql = sample_graphql_fixture();
        let cmp = json!({
            "aheadBy": 2,
            "behindBy": 0,
            "compareStatus": "ahead",
            "mergeBaseSha": BASE_SHA
        });

        let script = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelif [ \"$1\" = \"api\" ] && [ \"$2\" = \"graphql\" ]; then\n  printf '%s\\n' '{gql}'\nelse\n  printf '%s\\n' '{cmp}'\nfi"
        );

        let (dir, gh_path) = write_mock_gh(&script);
        let result = review_bundle_with_gh(base_input(), &gh_path)
            .await
            .expect("bundle succeeds");
        let _ = fs::remove_dir_all(dir);

        assert_eq!(result["viewer"], "reviewer-user");
        let pr = &result["pullRequest"];
        assert_eq!(pr["branchComparison"]["compareStatus"], "ahead");
        assert_eq!(pr["branchComparison"]["behindBy"], 0);
        assert_eq!(pr["copilotReview"]["body"], "Newer review");
        assert_eq!(pr["checks"]["contexts"]["summary"]["SUCCESS"], 1);
        assert_eq!(
            pr["checks"]["contexts"]["nodes"].as_array().unwrap().len(),
            1
        );
        assert_eq!(pr["reviewThreads"]["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(pr["reviewThreads"]["nodes"][0]["id"], "PRRT_open");
        let comments = pr["viewerComments"]["nodes"].as_array().unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0]["id"], "IC_3");
    }

    #[tokio::test]
    async fn rejects_mismatched_head_sha_and_viewer_identity() {
        let stale_head = "9999999999999999999999999999999999999999";
        let auth = json!({
            "hosts": { "github.com": [{ "active": true, "login": "reviewer-user" }] }
        });
        let gql_head_mismatch = json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "repository": { "pullRequest": { "headRefOid": HEAD_SHA } }
            }
        });
        let script = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelse\n  printf '%s\\n' '{gql_head_mismatch}'\nfi"
        );

        let (dir, gh_path) = write_mock_gh(&script);
        let mut input = base_input();
        input.threads_cursor = Some("cursor_next".into());
        input.expected_head_sha = Some(stale_head.into());
        let err = review_bundle_with_gh(input, &gh_path).await.unwrap_err();
        let _ = fs::remove_dir_all(dir);
        assert_eq!(
            err,
            "The PR head changed. Restart the review from its first page."
        );

        let gql_viewer_mismatch = json!({
            "data": {
                "viewer": { "login": "different-user" },
                "repository": { "pullRequest": { "headRefOid": HEAD_SHA } }
            }
        });
        let script_viewer = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelse\n  printf '%s\\n' '{gql_viewer_mismatch}'\nfi"
        );
        let (dir2, gh_path2) = write_mock_gh(&script_viewer);
        let err2 = review_bundle_with_gh(base_input(), &gh_path2)
            .await
            .unwrap_err();
        let _ = fs::remove_dir_all(dir2);
        assert_eq!(
            err2,
            "GitHub API identity differs from the active gh account or could not be verified."
        );
    }

    #[tokio::test]
    async fn mcp_handler_returns_structured_error_when_concurrency_limit_is_reached() {
        let server = Ghbrief::new(0);
        let call = server.pr_review_bundle(Parameters(base_input())).await;
        assert_eq!(call.is_error, Some(true));
        assert_eq!(
            call.structured_content,
            Some(json!({ "message": "Too many concurrent reviews. Retry shortly." }))
        );
    }
}
