#![recursion_limit = "256"]

#[cfg(unix)]
mod unix_dispatch_tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use ghbrief::{
        Ghbrief,
        dispatch::{DispatchScanInput, dispatch_scan_with_gh},
    };
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, json};

    const BASE_SHA: &str = "1111111111111111111111111111111111111111";
    const BUMP_HEAD: &str = "2222222222222222222222222222222222222222";
    const CODE_HEAD: &str = "3333333333333333333333333333333333333333";
    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_mock_gh(script_body: &str) -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ghbrief_dispatch_{}_{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let script = dir.join("gh");
        fs::write(&script, format!("#!/bin/sh\nset -eu\n{script_body}\n"))
            .expect("write mock gh script");
        let mut perms = fs::metadata(&script).expect("stat mock gh").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod mock gh");
        (dir, script)
    }

    fn base_input() -> DispatchScanInput {
        DispatchScanInput {
            owner: "octocat".into(),
            repo: "example".into(),
            host: None,
            cursor: None,
            include_drafts: None,
        }
    }

    fn bump_pr_node() -> Value {
        json!({
            "number": 10,
            "title": "build(deps): bump serde from 1.0.200 to 1.0.210",
            "url": "https://github.com/octocat/example/pull/10",
            "createdAt": "2026-11-30T08:00:00Z",
            "isDraft": false,
            "mergeable": "MERGEABLE",
            "reviewDecision": "REVIEW_REQUIRED",
            "author": { "__typename": "Bot", "login": "dependabot" },
            "baseRefName": "main",
            "baseRefOid": BASE_SHA,
            "headRefName": "dependabot/cargo/serde-1.0.210",
            "headRefOid": BUMP_HEAD,
            "baseRef": { "target": { "oid": BASE_SHA } },
            "viewerReactions": [
                { "content": "EYES", "viewerHasReacted": false },
                { "content": "THUMBS_UP", "viewerHasReacted": true }
            ],
            "viewerReview": {
                "nodes": [{
                    "state": "APPROVED",
                    "submittedAt": "2026-11-30T09:00:00Z",
                    "url": "https://github.com/octocat/example/pull/10#pullrequestreview-1",
                    "commit": { "oid": BUMP_HEAD }
                }]
            },
            "head": {
                "nodes": [{
                    "commit": {
                        "oid": BUMP_HEAD,
                        "statusCheckRollup": { "state": "SUCCESS" }
                    }
                }]
            }
        })
    }

    fn code_and_draft_nodes() -> Vec<Value> {
        let draft = json!({
            "number": 11,
            "title": "wip: draft experiment",
            "url": "https://github.com/octocat/example/pull/11",
            "createdAt": "2026-11-30T09:00:00Z",
            "isDraft": true,
            "mergeable": "UNKNOWN",
            "reviewDecision": null,
            "author": { "__typename": "User", "login": "dev-a" },
            "baseRefName": "main",
            "baseRefOid": BASE_SHA,
            "headRefName": "feat/wip",
            "headRefOid": CODE_HEAD,
            "baseRef": { "target": { "oid": BASE_SHA } },
            "viewerReactions": [],
            "viewerReview": { "nodes": [] },
            "head": { "nodes": [] }
        });
        let code = json!({
            "number": 12,
            "title": "feat: add batch endpoint",
            "url": "https://github.com/octocat/example/pull/12",
            "createdAt": "2026-11-30T10:00:00Z",
            "isDraft": false,
            "mergeable": "MERGEABLE",
            "reviewDecision": "REVIEW_REQUIRED",
            "author": { "__typename": "User", "login": "dev-b" },
            "baseRefName": "main",
            "baseRefOid": BASE_SHA,
            "headRefName": "feat/batch",
            "headRefOid": CODE_HEAD,
            "baseRef": { "target": { "oid": BASE_SHA } },
            "viewerReactions": [{ "content": "EYES", "viewerHasReacted": true }],
            "viewerReview": { "nodes": [] },
            "head": {
                "nodes": [{
                    "commit": {
                        "oid": CODE_HEAD,
                        "statusCheckRollup": { "state": "PENDING" }
                    }
                }]
            }
        });
        vec![bump_pr_node(), draft, code]
    }

    #[test]
    fn validate_rejects_invalid_inputs() {
        let mut bad = base_input();
        bad.owner = "../bad".into();
        assert!(bad.validate("github.com").is_err());

        let mut bad_cursor = base_input();
        bad_cursor.cursor = Some(String::new());
        assert!(bad_cursor.validate("github.com").is_err());
    }

    #[tokio::test]
    async fn scans_open_prs_excludes_drafts_normalizes_dependabot_and_attaches_comparisons() {
        let auth = json!({
            "hosts": { "github.com": [{ "active": true, "login": "reviewer-user" }] }
        });
        let gql = json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "repository": {
                    "pullRequests": {
                        "nodes": code_and_draft_nodes(),
                        "pageInfo": { "hasNextPage": false, "endCursor": "CUR_END" }
                    }
                }
            }
        });
        let cmp = json!({
            "aheadBy": 1,
            "behindBy": 3,
            "compareStatus": "behind",
            "mergeBaseSha": BASE_SHA
        });

        let script = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelif [ \"$1\" = \"api\" ] && [ \"$2\" = \"graphql\" ]; then\n  printf '%s\\n' '{gql}'\nelse\n  printf '%s\\n' '{cmp}'\nfi"
        );

        let (dir, gh_path) = write_mock_gh(&script);
        let result = dispatch_scan_with_gh(base_input(), &gh_path)
            .await
            .expect("dispatch scan succeeds");
        let _ = fs::remove_dir_all(dir);

        assert_eq!(
            result["summary"],
            json!({ "bump": 1, "code": 1, "draftSkipped": 1 })
        );
        let nodes = result["pullRequests"]["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);

        assert_eq!(nodes[0]["number"], 10);
        assert_eq!(nodes[0]["author"]["login"], "dependabot[bot]");
        assert_eq!(nodes[0]["kind"], "bump");
        assert_eq!(nodes[0]["viewerApprovedCurrentHead"], true);
        assert_eq!(nodes[0]["activeViewerReactions"], json!(["THUMBS_UP"]));
        assert_eq!(nodes[0]["branchComparison"]["behindBy"], 3);

        assert_eq!(nodes[1]["number"], 12);
        assert_eq!(nodes[1]["kind"], "code");
        assert_eq!(nodes[1]["viewerApprovedCurrentHead"], false);
        assert_eq!(nodes[1]["checksState"], "PENDING");
        assert_eq!(nodes[1]["activeViewerReactions"], json!(["EYES"]));
    }

    #[tokio::test]
    async fn mcp_dispatch_scan_returns_structured_error_when_saturated() {
        let server = Ghbrief::new(0);
        let call = server.pr_dispatch_scan(Parameters(base_input())).await;
        assert_eq!(call.is_error, Some(true));
        assert_eq!(
            call.structured_content,
            Some(json!({ "message": "Too many concurrent requests. Retry shortly." }))
        );
    }
}
