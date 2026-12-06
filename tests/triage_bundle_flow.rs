#![recursion_limit = "256"]

#[cfg(unix)]
mod unix_triage_tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use ghbrief::{
        Ghbrief,
        triage::{IssueTriageInput, deduplicate_timeline, issue_triage_bundle_with_gh},
    };
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, json};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_mock_gh(script_body: &str) -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ghbrief_triage_{}_{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let script = dir.join("gh");
        fs::write(&script, format!("#!/bin/sh\nset -eu\n{script_body}\n"))
            .expect("write mock gh script");
        let mut perms = fs::metadata(&script).expect("stat mock gh").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod mock gh");
        (dir, script)
    }

    fn base_input() -> IssueTriageInput {
        IssueTriageInput {
            owner: "octocat".into(),
            repo: "example".into(),
            number: 42,
            host: None,
            comments_cursor: None,
            timeline_cursor: None,
            sub_issues_cursor: None,
        }
    }

    #[test]
    fn validate_checks_issue_number_and_cursors() {
        let mut bad = base_input();
        bad.number = -1;
        assert!(bad.validate("github.com").is_err());

        let mut bad_cur = base_input();
        bad_cur.timeline_cursor = Some(String::new());
        assert!(bad_cur.validate("github.com").is_err());
    }

    #[test]
    fn deduplicates_timeline_events_by_repo_and_number() {
        let timeline = json!({
            "nodes": [
                {
                    "__typename": "CrossReferencedEvent",
                    "createdAt": "2026-11-29T10:00:00Z",
                    "isCrossRepository": false,
                    "willCloseTarget": false,
                    "source": {
                        "__typename": "PullRequest",
                        "number": 99,
                        "title": "feat: implement parser",
                        "state": "OPEN",
                        "isDraft": false,
                        "merged": false,
                        "url": "https://github.com/octocat/example/pull/99",
                        "repository": { "nameWithOwner": "octocat/example" }
                    }
                },
                {
                    "__typename": "ConnectedEvent",
                    "createdAt": "2026-11-30T12:00:00Z",
                    "isCrossRepository": false,
                    "subject": {
                        "__typename": "PullRequest",
                        "number": 99,
                        "title": "feat: implement parser",
                        "state": "OPEN",
                        "isDraft": false,
                        "merged": false,
                        "url": "https://github.com/octocat/example/pull/99",
                        "repository": { "nameWithOwner": "octocat/example" }
                    }
                }
            ],
            "pageInfo": { "hasNextPage": false, "endCursor": "END_TL" }
        });

        let deduped = deduplicate_timeline(&timeline);
        let nodes = deduped["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["key"], "octocat/example#99");
        assert_eq!(nodes[0]["latestEventAt"], "2026-11-30T12:00:00Z");
        assert_eq!(nodes[0]["events"], json!(["cross_referenced", "connected"]));
    }

    fn sample_issue_graphql() -> Value {
        json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "repository": {
                    "issue": {
                        "id": "I_42",
                        "number": 42,
                        "title": "Support batch import",
                        "body": "Acceptance criteria...",
                        "url": "https://github.com/octocat/example/issues/42",
                        "state": "OPEN",
                        "stateReason": null,
                        "createdAt": "2026-11-28T10:00:00Z",
                        "updatedAt": "2026-11-30T10:00:00Z",
                        "lastEditedAt": null,
                        "author": { "__typename": "User", "login": "pm-user" },
                        "issueType": { "name": "Task" },
                        "status": { "name": "In progress", "category": { "key": "started", "name": "Started", "state": "OPEN", "stateReason": null } },
                        "labels": { "nodes": [{ "name": "enhancement" }] },
                        "assignees": { "nodes": [{ "login": "dev-a" }] },
                        "duplicateOf": null,
                        "parent": { "number": 10, "title": "Epic", "state": "OPEN", "stateReason": null, "url": "https://github.com/octocat/example/issues/10", "issueType": { "name": "Epic" }, "status": null, "repository": { "nameWithOwner": "octocat/example" }, "parent": null },
                        "subIssues": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "blockedBy": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "blocking": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "relatesTo": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "closedByPullRequestsReferences": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "projectItems": {
                            "nodes": [{
                                "project": { "number": 5, "title": "Roadmap", "url": "https://github.com/orgs/octocat/projects/5", "owner": { "login": "octocat" } },
                                "fieldValues": {
                                    "nodes": [
                                        { "__typename": "ProjectV2ItemFieldTextValue", "text": "Support batch import", "field": { "name": "Title" } },
                                        { "__typename": "ProjectV2ItemFieldSingleSelectValue", "name": "In Progress", "field": { "name": "Status" } },
                                        { "__typename": "ProjectV2ItemFieldIterationValue", "title": "Sprint 12", "startDate": "2026-11-24", "field": { "name": "Sprint" } }
                                    ]
                                }
                            }],
                            "pageInfo": { "hasNextPage": false, "endCursor": null }
                        },
                        "comments": {
                            "nodes": [
                                { "id": "IC_cmd", "databaseId": 1, "url": "https://example.com/1", "createdAt": "2026-11-29T00:00:00Z", "updatedAt": "2026-11-29T00:00:00Z", "lastEditedAt": null, "author": { "__typename": "User", "login": "dev-a" }, "body": "/assign", "isMinimized": false, "minimizedReason": null, "viewerCanMinimize": false },
                                { "id": "IC_note", "databaseId": 2, "url": "https://example.com/2", "createdAt": "2026-11-30T00:00:00Z", "updatedAt": "2026-11-30T00:00:00Z", "lastEditedAt": null, "author": { "__typename": "User", "login": "pm-user" }, "body": "Confirmed scope.", "isMinimized": false, "minimizedReason": null, "viewerCanMinimize": false }
                            ],
                            "pageInfo": { "hasNextPage": false, "endCursor": null }
                        },
                        "timelineItems": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } }
                    }
                }
            }
        })
    }

    #[tokio::test]
    async fn assembles_issue_triage_bundle_and_compacts_projects_and_comments() {
        let auth = json!({
            "hosts": { "github.com": [{ "active": true, "login": "reviewer-user" }] }
        });
        let gql = sample_issue_graphql();
        let script = format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelse\n  printf '%s\\n' '{gql}'\nfi"
        );

        let (dir, gh_path) = write_mock_gh(&script);
        let res = issue_triage_bundle_with_gh(base_input(), &gh_path)
            .await
            .expect("triage bundle succeeds");
        let _ = fs::remove_dir_all(dir);

        let issue = &res["issue"];
        assert_eq!(res["viewer"], "reviewer-user");
        assert_eq!(issue["updatedAt"], "2026-11-30T10:00:00Z");
        assert_eq!(issue["author"]["login"], "pm-user");
        assert_eq!(issue["labels"], json!(["enhancement"]));
        assert_eq!(issue["assignees"], json!(["dev-a"]));
        assert_eq!(
            issue["projectItems"]["nodes"][0]["fields"]["Status"],
            "In Progress"
        );
        assert!(
            issue["projectItems"]["nodes"][0]["fields"]
                .get("Title")
                .is_none()
        );
        let comments = issue["comments"]["nodes"].as_array().unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0]["id"], "IC_note");
    }

    #[tokio::test]
    async fn triage_reports_recognized_cli_failures_without_exposing_stderr() {
        let auth = json!({
            "hosts": { "github.com": [{ "active": true, "login": "reviewer-user" }] }
        });
        for (stderr, expected) in [
            (
                "dial tcp: lookup api.github.com: no such host",
                "Check DNS and network access from the ghbrief environment.",
            ),
            (
                "gh: Your token has not been granted the required scopes to execute this query. The number field requires one of the following scopes: ['read:project'], but your token has only been granted the: ['repo'] scopes.",
                "GitHub Projects data requires the read:project scope on the active gh credential.",
            ),
            (
                "gh: error",
                "Check authentication, repository access and rate limits.",
            ),
        ] {
            let stderr = stderr.replace('\'', "'\\''");
            let script = format!(
                "if [ \"$1\" = auth ]; then printf '%s\\n' '{auth}'; else printf '%s\\n' '{stderr} private-detail' >&2; exit 1; fi"
            );
            let (dir, gh_path) = write_mock_gh(&script);
            let result = issue_triage_bundle_with_gh(base_input(), &gh_path).await;
            let _ = fs::remove_dir_all(dir);

            let error = result.expect_err("the GitHub query fails");
            assert!(error.ends_with(expected), "{error}");
            assert!(!error.contains("private-detail"));
        }
    }

    #[tokio::test]
    async fn mcp_triage_returns_structured_error_when_saturated() {
        let server = Ghbrief::new(0);
        let call = server.issue_triage_bundle(Parameters(base_input())).await;
        assert_eq!(call.is_error, Some(true));
    }
}
