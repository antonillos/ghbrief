#![recursion_limit = "256"]

#[cfg(unix)]
mod unix_scan_tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use ghbrief::{
        Ghbrief,
        scan::{IssueDispatchScanInput, issue_dispatch_scan_with_gh},
    };
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, json};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_mock_gh(script_body: &str) -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ghbrief_scan_{}_{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let script = dir.join("gh");
        fs::write(&script, format!("#!/bin/sh\nset -eu\n{script_body}\n"))
            .expect("write mock gh script");
        let mut perms = fs::metadata(&script).expect("stat mock gh").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod mock gh");
        (dir, script)
    }

    fn base_input() -> IssueDispatchScanInput {
        IssueDispatchScanInput {
            owner: "octocat".into(),
            repo: "example".into(),
            host: None,
            cursor: None,
            reviewer_login: None,
        }
    }

    fn mock_script(gql: &str) -> String {
        let auth = r#"{"hosts":{"github.com":[{"active":true,"login":"reviewer-user"}]}}"#;
        format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelif [ \"$1\" = \"api\" ] && [ \"$2\" = \"graphql\" ]; then\n  printf '%s\\n' '{gql}'\nelse\n  exit 9\nfi",
            auth = auth.replace('\'', "'\\''"),
            gql = gql.replace('\'', "'\\''"),
        )
    }

    fn issue_node(number: i64, title: &str, body: &str) -> Value {
        json!({
            "number": number,
            "title": title,
            "body": body,
            "createdAt": "2026-11-30T08:00:00Z",
            "comments": {
                "totalCount": 3,
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [
                    {
                        "databaseId": 30,
                        "updatedAt": "2026-11-30T10:00:00Z",
                        "body": "from other, with \"quotes\" and \\backslash\\",
                        "author": { "__typename": "User", "login": "other-user" }
                    },
                    {
                        "databaseId": 10,
                        "updatedAt": "2026-11-30T09:00:00Z",
                        "body": "reviewer comment excluded",
                        "author": { "__typename": "User", "login": "REVIEWER-USER" }
                    },
                    {
                        "databaseId": 20,
                        "updatedAt": "2026-11-30T09:30:00Z",
                        "body": "bot chatter",
                        "author": { "__typename": "Bot", "login": "some-bot" }
                    }
                ]
            }
        })
    }

    fn graphql_payload() -> String {
        json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "repository": {
                    "issues": {
                        "nodes": [
                            issue_node(7, "Issue with \"escapes\" and \\slash\\", "Body with\nnewline\ttab"),
                            issue_node(8, "Second", "Second body")
                        ],
                        "pageInfo": { "hasNextPage": true, "endCursor": "CUR" }
                    }
                }
            }
        })
        .to_string()
    }

    #[tokio::test]
    async fn fingerprints_issues_excluding_reviewer_and_bots() {
        let script = mock_script(&graphql_payload());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = issue_dispatch_scan_with_gh(base_input(), &gh_path)
            .await
            .expect("scan succeeds");
        let _ = fs::remove_dir_all(dir);

        assert_eq!(result["reviewerLogin"], "reviewer-user");
        let nodes = result["issues"]["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);
        assert_eq!(result["issues"]["pageInfo"]["hasNextPage"], true);
        assert_eq!(result["issues"]["pageInfo"]["endCursor"], "CUR");

        let first = &nodes[0];
        assert_eq!(first["number"], 7);
        assert_eq!(first["commentCount"], 3);
        assert_eq!(first["commentsHaveNextPage"], false);
        assert!(first["fingerprint"].as_str().is_some());
        assert_eq!(first["fingerprint"].as_str().unwrap().len(), 16);
        assert!(first.get("comments").is_none());
        assert!(first["fingerprint"] != nodes[1]["fingerprint"]);

        // Fingerprint must be stable: rerun against a fresh identical mock.
        let (stable_dir, stable_gh) = write_mock_gh(&script);
        let again = issue_dispatch_scan_with_gh(base_input(), &stable_gh)
            .await
            .expect("rescan succeeds");
        let _ = fs::remove_dir_all(stable_dir);
        assert_eq!(
            again["issues"]["nodes"][0]["fingerprint"],
            first["fingerprint"]
        );
    }

    #[tokio::test]
    async fn fingerprint_tracks_content_and_order_changes() {
        // Same issue, new non-reviewer comment appended: fingerprint must change.
        let value: Value = {
            let payload = graphql_payload();
            serde_json::from_str(&payload).unwrap()
        };
        let mut node = value;
        node["data"]["repository"]["issues"]["nodes"][0]["comments"]["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "databaseId": 40,
                "updatedAt": "2026-11-30T11:00:00Z",
                "body": "newest comment",
                "author": { "__typename": "User", "login": "other-user" }
            }));
        node["data"]["repository"]["issues"]["nodes"][0]["comments"]["totalCount"] = json!(4);

        let changed_script = mock_script(&node.to_string());
        let reference_script = mock_script(&graphql_payload());
        let (changed_dir, changed_gh) = write_mock_gh(&changed_script);
        let (reference_dir, reference_gh) = write_mock_gh(&reference_script);
        let result = issue_dispatch_scan_with_gh(base_input(), &changed_gh)
            .await
            .expect("scan succeeds");
        let original = issue_dispatch_scan_with_gh(base_input(), &reference_gh)
            .await
            .expect("reference scan succeeds");
        let _ = fs::remove_dir_all(changed_dir);
        let _ = fs::remove_dir_all(reference_dir);
        assert_ne!(
            result["issues"]["nodes"][0]["fingerprint"],
            original["issues"]["nodes"][0]["fingerprint"]
        );
        assert_eq!(
            result["issues"]["nodes"][0]["commentCount"],
            original["issues"]["nodes"][0]["commentCount"]
                .as_i64()
                .unwrap_or(0)
                + 1
        );
    }

    #[test]
    fn fingerprint_matches_javascript_reference() {
        // Reference value computed in JavaScript with the dispatcher's FNV-1a
        // algorithm over JSON.stringify of the canonical object for this mock
        // issue: reviewer comment (id 10) excluded, bot (id 20) and user
        // (id 30) kept, sorted by id.
        let script = mock_script(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/fnv_fixture_gql.json"
            ))
            .expect("read fixture"),
        );
        let (dir, gh_path) = write_mock_gh(&script);
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let result = rt
            .block_on(issue_dispatch_scan_with_gh(base_input(), &gh_path))
            .expect("scan succeeds");
        let _ = fs::remove_dir_all(dir);
        assert_eq!(
            result["issues"]["nodes"][0]["fingerprint"],
            json!("e2dbab049c32a4b4")
        );
    }

    fn label_list(count: usize, prefix: &str) -> Value {
        let names: Vec<Value> = (0..count)
            .map(|index| json!({ "name": format!("{prefix}{index}") }))
            .collect();
        json!({ "totalCount": count, "nodes": names })
    }

    #[tokio::test]
    async fn shapes_skip_classification_metadata_without_fingerprint_change() {
        let script = mock_script(&graphql_payload());
        let (dir, gh_path) = write_mock_gh(&script);
        let baseline = issue_dispatch_scan_with_gh(base_input(), &gh_path)
            .await
            .expect("baseline scan succeeds");
        let _ = fs::remove_dir_all(dir);

        let mut node: Value = serde_json::from_str(&graphql_payload()).unwrap();
        let first = &mut node["data"]["repository"]["issues"]["nodes"][0];
        first["issueType"] = json!({ "name": "Bug" });
        first["labels"] = label_list(12, "deployment-tag-");
        let with_metadata = mock_script(&node.to_string());
        let (meta_dir, meta_gh) = write_mock_gh(&with_metadata);
        let result = issue_dispatch_scan_with_gh(base_input(), &meta_gh)
            .await
            .expect("scan succeeds");
        let _ = fs::remove_dir_all(meta_dir);

        let shaped = &result["issues"]["nodes"][0];
        assert_eq!(shaped["issueType"], json!("Bug"));
        assert_eq!(shaped["labels"].as_array().map(Vec::len), Some(10));
        assert_eq!(shaped["labelsHaveMore"], true);
        assert!(shaped.get("comments").is_none());
        assert_eq!(
            shaped["fingerprint"],
            baseline["issues"]["nodes"][0]["fingerprint"]
        );

        let second = &mut node["data"]["repository"]["issues"]["nodes"][1];
        second["issueType"] = Value::Null;
        second["labels"] = json!({ "totalCount": 0, "nodes": [] });
        let sparse_script = mock_script(&node.to_string());
        let (sparse_dir, sparse_gh) = write_mock_gh(&sparse_script);
        let sparse = issue_dispatch_scan_with_gh(base_input(), &sparse_gh)
            .await
            .expect("sparse scan succeeds");
        let _ = fs::remove_dir_all(sparse_dir);

        let shaped = &sparse["issues"]["nodes"][1];
        assert_eq!(shaped["issueType"], Value::Null);
        assert_eq!(shaped["labels"], json!([]));
        assert_eq!(shaped["labelsHaveMore"], false);
        assert_eq!(
            shaped["fingerprint"],
            baseline["issues"]["nodes"][1]["fingerprint"]
        );
    }

    #[tokio::test]
    async fn shapes_scan_without_metadata_when_absent() {
        let script = mock_script(&graphql_payload());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = issue_dispatch_scan_with_gh(base_input(), &gh_path)
            .await
            .expect("scan succeeds");
        let _ = fs::remove_dir_all(dir);

        for node in result["issues"]["nodes"].as_array().unwrap() {
            assert_eq!(node["issueType"], Value::Null);
            assert_eq!(node["labels"], json!([]));
            assert_eq!(node["labelsHaveMore"], false);
        }
    }

    #[tokio::test]
    async fn fingerprints_comments_from_later_pages() {
        let baseline = scan_paged_issue("original comment", false).await.unwrap();
        let changed = scan_paged_issue("edited comment", false).await.unwrap();
        let first = &baseline["issues"]["nodes"][0];
        let second = &changed["issues"]["nodes"][0];
        assert_eq!(first["commentsHaveNextPage"], true);
        assert_eq!(first["commentCount"], second["commentCount"]);
        assert_ne!(first["fingerprint"], second["fingerprint"]);
    }

    #[tokio::test]
    async fn rejects_a_comment_page_that_repeats_its_cursor() {
        let error = scan_paged_issue("same comment", true).await.unwrap_err();
        assert_eq!(error, "GitHub did not advance issue comment pagination.");
    }

    async fn scan_paged_issue(body: &str, repeats_cursor: bool) -> Result<Value, String> {
        let mut initial: Value = serde_json::from_str(&graphql_payload()).unwrap();
        let issue = &mut initial["data"]["repository"]["issues"]["nodes"][0];
        issue["comments"]["pageInfo"] = json!({ "hasNextPage": true, "endCursor": "MORE" });
        issue["comments"]["totalCount"] = json!(101);
        let next = json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "repository": { "issue": { "comments": {
                    "pageInfo": { "hasNextPage": repeats_cursor, "endCursor": "MORE" },
                    "nodes": [{ "databaseId": "4200000000", "body": body }]
                } } }
            }
        });
        let script = format!(
            "case \"$*\" in\n  *number=7*cursor=MORE*) printf '%s\\n' '{next}'; exit 0 ;;\nesac\n{}",
            mock_script(&initial.to_string())
        );
        let (dir, gh_path) = write_mock_gh(&script);
        let output = issue_dispatch_scan_with_gh(base_input(), &gh_path).await;
        let _ = fs::remove_dir_all(dir);
        output
    }

    #[tokio::test]
    async fn rejects_fingerprinting_when_a_comment_has_no_id() {
        let mut payload: Value = serde_json::from_str(&graphql_payload()).unwrap();
        payload["data"]["repository"]["issues"]["nodes"][0]["comments"]["nodes"][0]["databaseId"] =
            Value::Null;
        let (dir, gh_path) = write_mock_gh(&mock_script(&payload.to_string()));
        let result = issue_dispatch_scan_with_gh(base_input(), &gh_path).await;
        let _ = fs::remove_dir_all(dir);
        assert_eq!(result.unwrap_err(), "Missing or invalid issue comment ID.");
    }

    #[test]
    fn validate_rejects_bad_repo() {
        let mut bad = base_input();
        bad.repo = "../bad".into();
        assert!(bad.validate("github.com").is_err());
    }

    #[tokio::test]
    async fn mcp_scan_returns_structured_error_when_saturated() {
        let server = Ghbrief::new(0);
        let call = server.issue_dispatch_scan(Parameters(base_input())).await;
        assert_eq!(call.is_error, Some(true));
        assert_eq!(
            call.structured_content,
            Some(json!({ "message": "Too many concurrent requests. Retry shortly." }))
        );
    }
}
