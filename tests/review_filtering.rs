use ghbrief::review::{ReviewInput, compact_checks, is_single_line_slash_command, keep_comment};
use serde_json::json;

fn valid_input() -> ReviewInput {
    ReviewInput {
        owner: "octocat".into(),
        repo: "hello-world".into(),
        number: 42,
        host: None,
        threads_cursor: None,
        checks_cursor: None,
        issues_cursor: None,
        comments_cursor: None,
        expected_head_sha: None,
    }
}

#[test]
fn validate_accepts_minimal_and_paginated_inputs() {
    let input = valid_input();
    assert!(input.validate("github.com").is_ok());

    let mut paginated = valid_input();
    paginated.threads_cursor = Some("Y3Vyc29yOnYyOpK5".into());
    paginated.expected_head_sha = Some("a".repeat(40));
    assert!(paginated.validate("ghe.example.com").is_ok());
}

#[test]
fn validate_rejects_invalid_owner_repo_number_and_host() {
    for bad_owner in ["", ".", "..", "owner/name", "owner space"] {
        let mut input = valid_input();
        input.owner = bad_owner.into();
        assert!(input.validate("github.com").is_err(), "{bad_owner}");
    }

    let mut bad_number = valid_input();
    bad_number.number = 0;
    assert!(bad_number.validate("github.com").is_err());

    let input = valid_input();
    for bad_host in ["localhost", "-bad.com", "bad-.com", "bad..com", ""] {
        assert!(input.validate(bad_host).is_err(), "{bad_host}");
    }
}

#[test]
fn validate_requires_full_expected_sha_when_paginating() {
    let mut missing_sha = valid_input();
    missing_sha.comments_cursor = Some("cursor_1".into());
    assert_eq!(
        missing_sha.validate("github.com").unwrap_err(),
        "Supply expected_head_sha with a continuation cursor."
    );

    let mut short_sha = valid_input();
    short_sha.checks_cursor = Some("cursor_1".into());
    short_sha.expected_head_sha = Some("1234abcd".into());
    assert_eq!(
        short_sha.validate("github.com").unwrap_err(),
        "Supply a full GitHub commit SHA."
    );

    let mut empty_cursor = valid_input();
    empty_cursor.issues_cursor = Some(String::new());
    empty_cursor.expected_head_sha = Some("f".repeat(40));
    assert_eq!(
        empty_cursor.validate("github.com").unwrap_err(),
        "Supply a cursor returned by the corresponding section."
    );
}

#[test]
fn slash_command_filter_distinguishes_commands_from_paths_and_prose() {
    assert!(is_single_line_slash_command("/merge"));
    assert!(is_single_line_slash_command("/deploy-staging --env pre"));
    assert!(is_single_line_slash_command("/rerun_checks all"));
    assert!(!is_single_line_slash_command("/path/to/file.rs"));
    assert!(!is_single_line_slash_command(
        "/test-qa\n\nSubstantive comment"
    ));
    assert!(!is_single_line_slash_command("Normal review comment"));
}

#[test]
fn relevant_comments_filter_noise_and_bound_minimized_bodies() {
    let cases = [
        ("User", "viewer", "/deploy-qa service", false),
        ("User", "viewer", "/rerun_checks --all", false),
        ("User", "viewer", "/path/to/file", true),
        ("User", "viewer", "/test-qa\n\nHere is the review.", true),
        ("User", "developer", "@Dependabot recreate", true),
        ("User", "developer", "Thanks @viewer!", true),
        ("User", "developer", "Thanks @viewer-other!", false),
        ("User", "developer", "Thanks @viewer_other!", false),
        (
            "User",
            "developer",
            "> Quoted passage from a prior verdict\n\nFixed in latest push.",
            true,
        ),
        (
            "User",
            "developer",
            "Addressed in response to #issuecomment-123456.",
            true,
        ),
        (
            "User",
            "developer",
            "Follow-up to #pullrequestreview-987654.",
            true,
        ),
        (
            "User",
            "developer",
            "Answered inline at #discussion_r42.",
            true,
        ),
        ("User", "developer", "LGTM, deploying now.", false),
        (
            "Bot",
            "ci-helper",
            "Response to <a href=\"https://github.com/o/r/pull/1#issuecomment-1\">message</a>",
            false,
        ),
        (
            "Bot",
            "quality-gate",
            "> Summary quote from automated report",
            false,
        ),
        ("Bot", "dependabot", "Recreating the pull request.", true),
        (
            "Bot",
            "dependabot[bot]",
            "Recreating the pull request.",
            true,
        ),
    ];
    for (kind, author, body, expected) in cases {
        let mut comment = json!({"author": {"__typename": kind, "login": author}, "body": body});
        assert_eq!(keep_comment(&mut comment, "viewer"), expected, "{body}");
        if expected {
            assert!(comment["author"].get("__typename").is_none());
        }
    }

    let mut archived = json!({
        "author": {"__typename": "User", "login": "viewer"},
        "body": "á".repeat(501),
        "isMinimized": true
    });
    assert!(keep_comment(&mut archived, "viewer"));
    assert_eq!(archived["body"].as_str().unwrap().chars().count(), 500);
    assert_eq!(archived["bodyTruncated"], true);
}

#[test]
fn compact_checks_aggregates_passing_and_skipped_while_preserving_actionable_items() {
    let mut checks = json!({
        "contexts": {
            "nodes": [
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SKIPPED"},
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SKIPPED"},
                {"__typename": "StatusContext", "state": "SUCCESS"},
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "FAILURE", "name": "e2e"},
                {"__typename": "CheckRun", "status": "QUEUED", "name": "build"}
            ],
            "pageInfo": {"hasNextPage": true, "endCursor": "next"}
        }
    });
    compact_checks(&mut checks);
    assert_eq!(
        checks["contexts"]["summary"],
        json!({"SKIPPED": 2, "SUCCESS": 1})
    );
    let nodes = checks["contexts"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["conclusion"], "FAILURE");
    assert_eq!(nodes[1]["status"], "QUEUED");
    assert_eq!(checks["contexts"]["pageInfo"]["endCursor"], "next");
}
