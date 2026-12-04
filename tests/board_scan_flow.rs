#![recursion_limit = "256"]

#[cfg(unix)]
mod unix_board_tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use ghbrief::{
        Ghbrief,
        board::{BoardScanInput, board_scan_with_gh},
    };
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::{Value, json};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn write_mock_gh(script_body: &str) -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ghbrief_board_{}_{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp test dir");
        let script = dir.join("gh");
        fs::write(&script, format!("#!/bin/sh\nset -eu\n{script_body}\n"))
            .expect("write mock gh script");
        let mut perms = fs::metadata(&script).expect("stat mock gh").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod mock gh");
        (dir, script)
    }

    fn base_input() -> BoardScanInput {
        BoardScanInput {
            org: "octocat".into(),
            number: 7,
            host: None,
            repository: None,
            status: None,
            statuses: None,
            title_contains: None,
            cursor: None,
        }
    }

    fn issue_item(number: i64, repo: &str, status: &str, sprint: Option<&str>) -> Value {
        let mut fields = vec![
            json!({ "__typename": "ProjectV2ItemFieldUserValue" }),
            json!({ "__typename": "ProjectV2ItemFieldTextValue", "field": { "name": "Title" }, "text": "ignored title" }),
            json!({ "__typename": "ProjectV2ItemFieldTextValue", "field": { "name": "Component" }, "text": "example-component" }),
        ];
        if let Some(sprint) = sprint {
            fields.push(json!({ "__typename": "ProjectV2ItemFieldIterationValue", "field": { "name": "Sprint" }, "title": sprint }));
        }
        json!({
            "content": {
                "__typename": "Issue",
                "number": number,
                "state": "OPEN",
                "repository": { "nameWithOwner": repo }
            },
            "status": { "name": status },
            "fieldValues": { "nodes": fields }
        })
    }

    fn pr_item(number: i64, repo: &str, state: &str) -> Value {
        json!({
            "content": {
                "__typename": "PullRequest",
                "number": number,
                "state": state,
                "repository": { "nameWithOwner": repo }
            },
            "status": { "name": "In Progress" },
            "fieldValues": {
                "nodes": [json!({ "__typename": "ProjectV2ItemFieldSingleSelectValue", "field": { "name": "Status" }, "name": "In Progress" })]
            }
        })
    }

    fn mock_script(gql: &str) -> String {
        let auth = r#"{"hosts":{"github.com":[{"active":true,"login":"reviewer-user"}]}}"#;
        format!(
            "if [ \"$1\" = \"auth\" ]; then\n  printf '%s\\n' '{auth}'\nelif [ \"$1\" = \"api\" ] && [ \"$2\" = \"graphql\" ]; then\n  printf '%s\\n' '{gql}'\nelse\n  exit 9\nfi",
            auth = auth.to_owned(),
            gql = gql.replace('\'', "'\\''"),
        )
    }

    fn payload() -> String {
        json!({
            "data": {
                "viewer": { "login": "reviewer-user" },
                "organization": {
                    "projectV2": {
                        "title": "Team Board",
                        "number": 7,
                        "owner": { "__typename": "Organization" },
                        "items": {
                            "totalCount": 4,
                            "pageInfo": { "hasNextPage": true, "endCursor": "CUR" },
                            "nodes": [
                                issue_item(10, "octocat/example", "In Progress", Some("Sprint 1")),
                                issue_item(11, "octocat/other", "Todo", None),
                                pr_item(20, "octocat/example", "OPEN"),
                                issue_item(12, "octocat/example", "DONE", None)
                            ]
                        }
                    }
                }
            }
        })
        .to_string()
    }

    #[tokio::test]
    async fn compacts_fields_and_applies_filters() {
        let script = mock_script(&payload());
        let (dir, gh_path) = write_mock_gh(&script);
        let result = board_scan_with_gh(base_input(), &gh_path)
            .await
            .expect("scan succeeds");
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(result["title"], "Team Board");
        assert_eq!(result["totalItems"], 4);
        assert_eq!(result["items"]["pageInfo"]["hasNextPage"], true);
        assert_eq!(result["items"]["pageInfo"]["endCursor"], "CUR");

        let nodes = result["items"]["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 4);

        let first = &nodes[0];
        assert!(first.get("title").is_none());
        assert_eq!(first["type"], "Issue");
        assert_eq!(first["number"], 10);
        assert_eq!(first["status"], "In Progress");
        let fields = first["fields"].as_array().unwrap();
        // Title dropped; fields sorted; Sprint iteration title compacted.
        let pairs: Vec<(String, String)> = fields
            .iter()
            .map(|f| {
                (
                    f[0].as_str().unwrap().to_owned(),
                    f[1].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert!(pairs.contains(&("Sprint".into(), "Sprint 1".into())));
        assert!(pairs.contains(&("Component".into(), "example-component".into())));
        assert!(!pairs.iter().any(|(name, _)| name == "Title"));

        // Pull request item keeps its state.
        assert_eq!(nodes[2]["type"], "PullRequest");
        assert_eq!(nodes[2]["state"], "OPEN");

        // Filters reuse fresh mocks because each mock self-deletes; the
        // filtered scans auto-paginate while the mock always reports
        // hasNextPage: true, so AUTO_PAGE_LIMIT (5) caps the loop and the
        // mock's fixed cursor keeps serving the same page.
        let mut by_repo = base_input();
        by_repo.repository = Some("OCTOCAT/example".into());
        let matching = 3_usize;
        let (repo_dir, repo_gh) = write_mock_gh(&script);
        let filtered = board_scan_with_gh(by_repo, &repo_gh).await.unwrap();
        let _ = fs::remove_dir_all(repo_dir);
        let f_nodes = filtered["items"]["nodes"].as_array().unwrap();
        assert_eq!(f_nodes.len(), matching * 5);
        assert!(f_nodes.iter().all(|n| n["repository"] == "octocat/example"));
        assert_eq!(filtered["items"]["autoPaged"], true);
        assert!(filtered["items"]["nextCursor"].as_str().is_some());

        let mut by_status = base_input();
        by_status.status = Some("todo".into());
        let (status_dir, status_gh) = write_mock_gh(&script);
        let status_filtered = board_scan_with_gh(by_status, &status_gh).await.unwrap();
        let _ = fs::remove_dir_all(status_dir);
        // One "Todo" item per mock page, five pages before the auto cap.
        assert_eq!(
            status_filtered["items"]["nodes"].as_array().unwrap().len(),
            5
        );
        assert_eq!(status_filtered["items"]["nodes"][0]["number"], 11);
    }

    fn paginated_title_fixture(include_title: bool) -> String {
        let mut first: Value = serde_json::from_str(&payload()).unwrap();
        let mut second = first.clone();
        let mut pr = pr_item(20, "octocat/example", "OPEN");
        pr["content"]["title"] = json!("Fix INGESTIÓN");
        let mut wrong_status = issue_item(12, "octocat/example", "Done", None);
        wrong_status["content"]["title"] = json!("Ingestión follow-up");
        let mut no_status = wrong_status.clone();
        no_status["status"] = Value::Null;
        let mut wrong_repo = issue_item(13, "octocat/other", "Todo", None);
        wrong_repo["content"]["title"] = json!("Ingestión in the other repo");
        let items = &mut first["data"]["organization"]["projectV2"]["items"];
        items["totalCount"] = json!(7);
        items["nodes"] = json!([pr, wrong_status, no_status, wrong_repo]);

        let mut issue = issue_item(10, "octocat/example", "En Revisión", None);
        issue["content"]["title"] = json!("Improve ingestión throughput");
        let mut wrong_title = issue_item(11, "octocat/example", "Todo", None);
        wrong_title["content"]["title"] = json!("Improve reporting");
        let no_title = issue_item(14, "octocat/example", "Todo", None);
        let items = &mut second["data"]["organization"]["projectV2"]["items"];
        items["totalCount"] = json!(7);
        items["nodes"] = json!([issue, wrong_title, no_title]);
        items["pageInfo"] = json!({ "hasNextPage": false, "endCursor": "LAST" });

        if !include_title {
            for page in [&mut first, &mut second] {
                let nodes = page["data"]["organization"]["projectV2"]["items"]["nodes"]
                    .as_array_mut()
                    .unwrap();
                for node in nodes {
                    node["content"].as_object_mut().unwrap().remove("title");
                }
            }
        }

        let auth = r#"{"hosts":{"github.com":[{"active":true,"login":"reviewer-user"}]}}"#;
        format!(
            r#"case "$*" in
  auth*) printf '%s\n' '{auth}' ;;
  *includeTitle={include_title}*cursor=CUR*) printf '%s\n' '{second}' ;;
  *includeTitle={include_title}*) printf '%s\n' '{first}' ;;
  *) exit 9 ;;
esac"#,
        )
    }

    #[tokio::test]
    async fn filters_issue_and_pr_titles_across_pages() {
        let (dir, gh_path) = write_mock_gh(&paginated_title_fixture(true));
        let mut input = base_input();
        input.repository = Some("example".into());
        input.statuses = Some(vec!["EN REVISIÓN".into(), "IN PROGRESS".into()]);
        input.title_contains = Some("Ingestión".into());
        let filtered = board_scan_with_gh(input, &gh_path).await.unwrap();
        let mut title_only = base_input();
        title_only.title_contains = Some("reporting".into());
        let title_filtered = board_scan_with_gh(title_only, &gh_path).await.unwrap();
        let mut statuses_only = base_input();
        statuses_only.statuses = Some(vec!["in progress".into()]);
        let (status_dir, status_gh) = write_mock_gh(&paginated_title_fixture(false));
        let status_filtered = board_scan_with_gh(statuses_only, &status_gh).await.unwrap();
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(status_dir);

        assert_eq!(filtered["totalItems"], 7);
        let items = &filtered["items"];
        let nodes = items["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0]["number"], 20);
        assert_eq!(nodes[0]["title"], "Fix INGESTIÓN");
        assert_eq!(nodes[1]["number"], 10);
        assert_eq!(nodes[1]["title"], "Improve ingestión throughput");
        assert_eq!(items["pageInfo"]["hasNextPage"], false);
        assert!(items["nextCursor"].is_null());
        assert_eq!(items["autoPaged"], true);

        let title_nodes = title_filtered["items"]["nodes"].as_array().unwrap();
        assert_eq!(title_nodes.len(), 1);
        assert_eq!(title_nodes[0]["number"], 11);
        assert_eq!(title_filtered["items"]["autoPaged"], true);
        assert_eq!(
            status_filtered["items"]["nodes"].as_array().unwrap().len(),
            1
        );
        assert!(status_filtered["items"]["nodes"][0].get("title").is_none());
        assert_eq!(status_filtered["items"]["autoPaged"], true);
    }

    #[test]
    fn validates_status_list_and_title_filter() {
        let mut input = base_input();
        input.statuses = Some(vec!["Todo".into()]);
        input.status = Some("In Progress".into());
        assert_eq!(
            input.validate("github.com"),
            Err("Supply either status or statuses.".into())
        );

        input.status = None;
        for statuses in [vec![], vec!["Todo".into(), "  ".into()]] {
            input.statuses = Some(statuses);
            assert!(input.validate("github.com").is_err());
        }

        input.statuses = Some(vec!["Todo".into()]);
        input.title_contains = Some("  ".into());
        assert!(input.validate("github.com").is_err());
    }

    #[test]
    fn validate_rejects_bad_inputs() {
        let mut bad = base_input();
        bad.org = "../bad".into();
        assert!(bad.validate("github.com").is_err());

        let mut bad_cursor = base_input();
        bad_cursor.cursor = Some(String::new());
        assert!(bad_cursor.validate("github.com").is_err());

        let mut bad_repo = base_input();
        bad_repo.repository = Some(String::new());
        assert!(bad_repo.validate("github.com").is_err());
    }

    #[tokio::test]
    async fn mcp_board_scan_returns_structured_error_when_saturated() {
        let server = Ghbrief::new(0);
        let call = server.board_scan(Parameters(base_input())).await;
        assert_eq!(call.is_error, Some(true));
        assert_eq!(
            call.structured_content,
            Some(json!({ "message": "Too many concurrent requests. Retry shortly." }))
        );
    }
}
