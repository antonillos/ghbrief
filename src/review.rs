use std::{collections::BTreeMap, path::Path};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::gh::{
    active_login, compare_commits, is_valid_full_sha, normalize_actor_login, normalize_host,
    run_gh, validate_optional_cursor, validate_repo_target, verify_graphql_viewer,
};
use crate::review_changes::{changed_files_section, diff_section};

const QUERY: &str = include_str!("review.graphql");
const MINIMIZED_BODY_LIMIT: usize = 500;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewInput {
    pub owner: String,
    pub repo: String,
    pub number: i32,
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
    /// Continue the reviewThreads section.
    pub threads_cursor: Option<String>,
    /// Continue the checks.contexts section.
    pub checks_cursor: Option<String>,
    /// Continue the closingIssuesReferences section.
    pub issues_cursor: Option<String>,
    /// Continue viewerComments toward older comments.
    pub comments_cursor: Option<String>,
    /// Pin follow-up pages to the headRefOid returned on the first page.
    pub expected_head_sha: Option<String>,
}

impl ReviewInput {
    pub fn is_initial_page(&self) -> bool {
        self.threads_cursor.is_none()
            && self.checks_cursor.is_none()
            && self.issues_cursor.is_none()
            && self.comments_cursor.is_none()
    }

    pub fn validate(&self, host: &str) -> Result<(), String> {
        if self.number <= 0 {
            return Err("Supply a GitHub owner, repository and positive PR number.".into());
        }
        validate_repo_target(&self.owner, &self.repo, host).map_err(|err| {
            if err == "Supply a valid GitHub owner and repository." {
                "Supply a GitHub owner, repository and positive PR number.".into()
            } else {
                err
            }
        })?;
        self.validate_cursors()
    }

    fn validate_cursors(&self) -> Result<(), String> {
        for cursor in [
            &self.threads_cursor,
            &self.checks_cursor,
            &self.issues_cursor,
            &self.comments_cursor,
        ] {
            validate_optional_cursor(cursor.as_deref())?;
        }
        if !self.is_initial_page() && self.expected_head_sha.is_none() {
            return Err("Supply expected_head_sha with a continuation cursor.".into());
        }
        if self
            .expected_head_sha
            .as_deref()
            .is_some_and(|sha| !is_valid_full_sha(sha))
        {
            return Err("Supply a full GitHub commit SHA.".into());
        }
        Ok(())
    }
}

pub async fn review_bundle(input: ReviewInput) -> Result<Value, String> {
    review_bundle_with_gh(input, Path::new("gh")).await
}

pub async fn review_bundle_with_gh(input: ReviewInput, gh_bin: &Path) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let initial_page = input.is_initial_page();
    let args = build_graphql_args(&input, &host, &login);

    let response: Value = run_gh(gh_bin, &args, "reading PR review data").await?;
    let mut pull = extract_verified_pr(&response, &login, input.expected_head_sha.as_deref())?;
    project_pr_sections(&mut pull, &login, initial_page)?;

    if initial_page {
        add_initial_extras(
            &mut pull,
            gh_bin,
            &host,
            &input.owner,
            &input.repo,
            input.number,
        )
        .await?;
    }

    Ok(json!({
        "host": host,
        "viewer": login,
        "viewerPermission": response["data"]["repository"]["viewerPermission"],
        "pullRequest": pull,
    }))
}

/// Attach the initial-page-only REST sections. Each one degrades to an
/// unavailable state on its own failure instead of failing the bundle.
async fn add_initial_extras(
    pull: &mut Map<String, Value>,
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    number: i32,
) -> Result<(), String> {
    let total = pull
        .remove("changedFilesCount")
        .and_then(|count| count.as_u64());
    let base = pull.remove("baseRef").unwrap_or(Value::Null)["target"]["oid"].clone();
    let comparison = compare_commits(gh_bin, host, owner, repo, &base, &pull["headRefOid"]).await;
    pull.insert("branchComparison".into(), comparison);
    let (files, diff) = tokio::join!(
        changed_files_section(gh_bin, host, owner, repo, number, total),
        diff_section(gh_bin, host, owner, repo, number),
    );
    if files["status"] == "available" || diff["status"] == "available" {
        let endpoint = format!("repos/{owner}/{repo}/pulls/{number}");
        let args = ["api", "--hostname", host, &endpoint];
        let current: Value =
            run_gh(gh_bin, &args, "verifying PR revision after reading changes").await?;
        let expected_base = pull.get("baseRefOid").and_then(Value::as_str);
        if current["head"]["sha"].as_str() != pull["headRefOid"].as_str()
            || current["base"]["sha"].as_str() != expected_base
        {
            return Err(
                "PR base or head changed while reading changes. Retry the initial page.".into(),
            );
        }
    }
    pull.insert("changedFiles".into(), files);
    pull.insert("diff".into(), diff);
    Ok(())
}

fn build_graphql_args(input: &ReviewInput, host: &str, login: &str) -> Vec<String> {
    let initial = input.is_initial_page();
    let mut args = vec![
        "api".into(),
        "graphql".into(),
        "--hostname".into(),
        host.to_owned(),
        "-f".into(),
        format!("query={QUERY}"),
        "-f".into(),
        format!("owner={}", input.owner),
        "-f".into(),
        format!("repo={}", input.repo),
        "-F".into(),
        format!("number={}", input.number),
        "-f".into(),
        format!("login={login}"),
    ];
    for (name, include) in [
        ("initial", initial),
        ("includeThreads", initial || input.threads_cursor.is_some()),
        ("includeChecks", initial || input.checks_cursor.is_some()),
        ("includeIssues", initial || input.issues_cursor.is_some()),
        (
            "includeComments",
            initial || input.comments_cursor.is_some(),
        ),
    ] {
        args.extend(["-F".into(), format!("{name}={include}")]);
    }
    for (name, cursor) in [
        ("threads", &input.threads_cursor),
        ("checks", &input.checks_cursor),
        ("issues", &input.issues_cursor),
        ("comments", &input.comments_cursor),
    ] {
        if let Some(cursor) = cursor {
            args.extend(["-f".into(), format!("{name}={cursor}")]);
        }
    }
    args
}

fn extract_verified_pr(
    response: &Value,
    expected_login: &str,
    expected_head_sha: Option<&str>,
) -> Result<Map<String, Value>, String> {
    let data = verify_graphql_viewer(response, expected_login, "reading the PR")?;
    let pull = data["repository"]["pullRequest"]
        .as_object()
        .cloned()
        .ok_or("Pull request is unavailable to the active gh account.")?;
    let head_sha = pull
        .get("headRefOid")
        .and_then(Value::as_str)
        .ok_or("GitHub did not return the PR head SHA.")?;
    if expected_head_sha.is_some_and(|expected| !head_sha.eq_ignore_ascii_case(expected)) {
        return Err("The PR head changed. Restart the review from its first page.".into());
    }
    Ok(pull)
}

pub fn mergeable_flag(state: &Value) -> Option<bool> {
    match state.as_str() {
        Some("MERGEABLE") => Some(true),
        Some("CONFLICTING") => Some(false),
        _ => None,
    }
}

fn project_pr_sections(
    pull: &mut Map<String, Value>,
    viewer: &str,
    initial_page: bool,
) -> Result<(), String> {
    if let Some(author) = pull.get_mut("author") {
        normalize_actor_login(author);
    }
    if let Some(state) = pull.get("mergeable") {
        pull.insert("isMergeable".into(), json!(mergeable_flag(state)));
    }
    if let Some(head_commit) = pull.remove("head") {
        let commit = &head_commit["nodes"][0]["commit"];
        if !commit.is_null() && commit["oid"] != pull["headRefOid"] {
            return Err("GitHub returned checks for a different PR head. Retry the review.".into());
        }
        let mut checks = commit["statusCheckRollup"].clone();
        if checks.is_object() {
            let state = match checks["state"].as_str() {
                Some("SUCCESS") => "passing",
                Some("FAILURE" | "ERROR") => "failing",
                _ => "pending",
            };
            let contexts = checks["contexts"].take();
            crate::effective_checks::annotate(
                &mut checks,
                &contexts,
                commit["oid"].as_str().unwrap_or_default(),
                state,
            );
            checks["contexts"] = contexts;
        }
        compact_checks(&mut checks);
        pull.insert("checks".into(), checks);
    }
    if let Some(comments) = pull
        .get_mut("viewerComments")
        .and_then(|section| section["nodes"].as_array_mut())
    {
        comments.retain_mut(|comment| keep_comment(comment, viewer));
    }
    if let Some(threads) = pull
        .get_mut("reviewThreads")
        .and_then(|section| section["nodes"].as_array_mut())
    {
        threads.retain(|thread| thread["isResolved"] == false);
    }
    if let Some(review) = pull.remove("viewerReview") {
        pull.insert("viewerReview".into(), review["nodes"][0].clone());
    }
    if initial_page {
        let latest = select_latest_copilot_review(pull);
        pull.insert("copilotReview".into(), latest);
    }
    Ok(())
}

fn select_latest_copilot_review(pull: &mut Map<String, Value>) -> Value {
    let copilot = pull.remove("copilotReview").unwrap_or(Value::Null);
    let bot = pull.remove("copilotBotReview").unwrap_or(Value::Null);
    [&copilot["nodes"][0], &bot["nodes"][0]]
        .into_iter()
        .filter(|review| !review.is_null())
        .max_by_key(|review| review["submittedAt"].as_str())
        .cloned()
        .unwrap_or(Value::Null)
}

pub fn keep_comment(comment: &mut Value, viewer: &str) -> bool {
    let body = comment["body"].as_str().unwrap_or_default();
    if is_single_line_slash_command(body.trim()) || is_excluded_bot(&comment["author"], viewer) {
        return false;
    }
    let author = comment["author"]["login"].as_str().unwrap_or_default();
    let relevant = author.eq_ignore_ascii_case(viewer)
        || is_dependabot_login(author)
        || has_review_reference_or_mention(body, viewer);
    if relevant {
        sanitize_retained_comment(comment);
    }
    relevant
}

fn is_dependabot_login(login: &str) -> bool {
    login.eq_ignore_ascii_case("dependabot") || login.eq_ignore_ascii_case("dependabot[bot]")
}

fn is_excluded_bot(author_obj: &Value, viewer: &str) -> bool {
    let login = author_obj["login"].as_str().unwrap_or_default();
    let is_bot = author_obj["__typename"] == "Bot" || login.ends_with("[bot]");
    is_bot && !is_dependabot_login(login) && !login.eq_ignore_ascii_case(viewer)
}

fn has_review_reference_or_mention(body: &str, viewer: &str) -> bool {
    let has_quote_or_link = body.contains("#issuecomment-")
        || body.contains("#pullrequestreview-")
        || body.contains("#discussion_r")
        || body.lines().any(|line| line.trim_start().starts_with('>'));
    has_quote_or_link || mentions_viewer_or_dependabot(body, viewer)
}

fn mentions_viewer_or_dependabot(body: &str, viewer: &str) -> bool {
    body.split(|ch: char| !ch.is_ascii_alphanumeric() && !matches!(ch, '@' | '-' | '_'))
        .filter_map(|word| word.strip_prefix('@'))
        .any(|login| login.eq_ignore_ascii_case("dependabot") || login.eq_ignore_ascii_case(viewer))
}

fn sanitize_retained_comment(comment: &mut Value) {
    if comment["isMinimized"] == true
        && let Some(body) = comment["body"].as_str()
    {
        let preview: String = body.chars().take(MINIMIZED_BODY_LIMIT).collect();
        if preview.len() < body.len() {
            comment["body"] = json!(preview);
            comment["bodyTruncated"] = json!(true);
        }
    }
    normalize_actor_login(&mut comment["author"]);
}

pub fn is_single_line_slash_command(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix('/') else {
        return false;
    };
    if trimmed.contains('\n') {
        return false;
    }
    let cmd = rest.split_whitespace().next().unwrap_or_default();
    !cmd.is_empty()
        && !cmd.contains('/')
        && cmd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn compact_checks(checks: &mut Value) {
    let Some(nodes) = checks
        .get_mut("contexts")
        .and_then(|contexts| contexts.get_mut("nodes"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    let mut summary = BTreeMap::<String, usize>::new();
    nodes.retain_mut(|node| {
        if let Some(outcome @ ("SKIPPED" | "SUCCESS")) = completed_check_outcome(node) {
            *summary.entry(outcome.to_owned()).or_default() += 1;
            return false;
        }
        if let Some(fields) = node.as_object_mut() {
            fields.remove("checkSuite");
        }
        if let Some(id) = node["detailsUrl"].as_str().and_then(actions_run_id) {
            node["runId"] = json!(id);
        }
        true
    });
    checks["contexts"]["summary"] = json!(summary);
}

fn actions_run_id(url: &str) -> Option<u64> {
    let path = url.split(['?', '#']).next()?;
    let (_, tail) = path.split_once("/actions/runs/")?;
    tail.split('/').next()?.parse().ok()
}

fn completed_check_outcome(node: &Value) -> Option<&str> {
    match node["__typename"].as_str() {
        Some("CheckRun") if node["status"] == "COMPLETED" => node["conclusion"].as_str(),
        Some("StatusContext") => node["state"].as_str(),
        _ => None,
    }
}
