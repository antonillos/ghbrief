use std::{
    collections::BTreeMap, ffi::OsStr, io::ErrorKind, path::Path, process::Stdio, time::Duration,
};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{process::Command, time::timeout};

const QUERY: &str = include_str!("review.graphql");
const COMMAND_TIMEOUT: Duration = Duration::from_secs(25);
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

#[derive(Deserialize)]
struct AuthStatus {
    hosts: BTreeMap<String, Vec<Account>>,
}

#[derive(Deserialize)]
struct Account {
    active: bool,
    login: String,
    error: Option<String>,
}

impl ReviewInput {
    pub fn is_initial_page(&self) -> bool {
        self.threads_cursor.is_none()
            && self.checks_cursor.is_none()
            && self.issues_cursor.is_none()
            && self.comments_cursor.is_none()
    }

    pub fn validate(&self, host: &str) -> Result<(), String> {
        if !is_valid_repo_segment(&self.owner)
            || !is_valid_repo_segment(&self.repo)
            || self.number <= 0
        {
            return Err("Supply a GitHub owner, repository and positive PR number.".into());
        }
        if !is_valid_hostname(host) {
            return Err("Supply a valid GitHub hostname.".into());
        }
        self.validate_cursors()
    }

    fn validate_cursors(&self) -> Result<(), String> {
        let cursors = [
            &self.threads_cursor,
            &self.checks_cursor,
            &self.issues_cursor,
            &self.comments_cursor,
        ];
        if cursors
            .iter()
            .filter_map(|cursor| cursor.as_deref())
            .any(|cursor| cursor.is_empty() || cursor.len() > 1024)
        {
            return Err("Supply a cursor returned by the corresponding section.".into());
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

fn is_valid_repo_segment(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name.len() <= 100
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn is_valid_hostname(host: &str) -> bool {
    host.len() <= 253 && host.contains('.') && host.split('.').all(is_valid_host_label)
}

fn is_valid_host_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_valid_full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

pub async fn review_bundle(input: ReviewInput) -> Result<Value, String> {
    review_bundle_with_gh(input, Path::new("gh")).await
}

pub async fn review_bundle_with_gh(input: ReviewInput, gh_bin: &Path) -> Result<Value, String> {
    let host = input
        .host
        .as_deref()
        .unwrap_or("github.com")
        .to_ascii_lowercase();
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let initial_page = input.is_initial_page();
    let args = build_graphql_args(&input, &host, &login);

    let response: Value = run_gh(gh_bin, &args, "reading PR review data").await?;
    let mut pull = extract_verified_pr(&response, &login, input.expected_head_sha.as_deref())?;
    let base_sha = pull.remove("baseRef").unwrap_or(Value::Null)["target"]["oid"].clone();
    project_pr_sections(&mut pull, &login, initial_page)?;

    if initial_page {
        let comparison = compare(
            gh_bin,
            &host,
            &input.owner,
            &input.repo,
            &base_sha,
            &pull["headRefOid"],
        )
        .await;
        pull.insert("branchComparison".into(), comparison);
    }

    Ok(json!({ "host": host, "viewer": login, "pullRequest": pull }))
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
    if response["errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(
            "GitHub returned GraphQL errors while reading the PR. Check repository permissions and any continuation cursor.".into(),
        );
    }
    let data = &response["data"];
    if !data["viewer"]["login"]
        .as_str()
        .is_some_and(|user| user.eq_ignore_ascii_case(expected_login))
    {
        return Err(
            "GitHub API identity differs from the active gh account or could not be verified."
                .into(),
        );
    }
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

fn project_pr_sections(
    pull: &mut Map<String, Value>,
    viewer: &str,
    initial_page: bool,
) -> Result<(), String> {
    if let Some(head_commit) = pull.remove("head") {
        let commit = &head_commit["nodes"][0]["commit"];
        if !commit.is_null() && commit["oid"] != pull["headRefOid"] {
            return Err("GitHub returned checks for a different PR head. Retry the review.".into());
        }
        let mut checks = commit["statusCheckRollup"].clone();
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
    if let Some(map) = comment["author"].as_object_mut() {
        map.remove("__typename");
    }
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
    nodes.retain(|node| {
        if let Some(outcome @ ("SKIPPED" | "SUCCESS")) = completed_check_outcome(node) {
            *summary.entry(outcome.to_owned()).or_default() += 1;
            return false;
        }
        true
    });
    checks["contexts"]["summary"] = json!(summary);
}

fn completed_check_outcome(node: &Value) -> Option<&str> {
    match node["__typename"].as_str() {
        Some("CheckRun") if node["status"] == "COMPLETED" => node["conclusion"].as_str(),
        Some("StatusContext") => node["state"].as_str(),
        _ => None,
    }
}

async fn compare(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    base: &Value,
    head: &Value,
) -> Value {
    let (Some(base), Some(head)) = (
        base.as_str().filter(|s| is_valid_full_sha(s)),
        head.as_str().filter(|s| is_valid_full_sha(s)),
    ) else {
        return json!({ "status": "unavailable" });
    };
    let endpoint = format!("repos/{owner}/{repo}/compare/{base}...{head}?page=1&per_page=1");
    let args = [
        "api",
        "--hostname",
        host,
        &endpoint,
        "--jq",
        "{aheadBy: .ahead_by, behindBy: .behind_by, compareStatus: .status, mergeBaseSha: .merge_base_commit.sha}",
    ];
    match run_gh::<Value>(gh_bin, &args, "comparing PR branches").await {
        Ok(result) => json!({
            "status": "available",
            "baseSha": base,
            "headSha": head,
            "aheadBy": result["aheadBy"],
            "behindBy": result["behindBy"],
            "compareStatus": result["compareStatus"],
            "mergeBaseSha": result["mergeBaseSha"],
        }),
        Err(message) => json!({
            "status": "unavailable",
            "baseSha": base,
            "headSha": head,
            "message": message,
        }),
    }
}

async fn active_login(gh_bin: &Path, host: &str) -> Result<String, String> {
    let args = [
        "auth",
        "status",
        "--active",
        "--hostname",
        host,
        "--json",
        "hosts",
    ];
    let mut status: AuthStatus = run_gh(gh_bin, &args, "checking the active account").await?;
    status
        .hosts
        .remove(host)
        .unwrap_or_default()
        .into_iter()
        .find(|account| account.active && account.error.is_none() && !account.login.is_empty())
        .map(|account| account.login)
        .ok_or_else(|| {
            format!(
                "No usable active gh account for {host}. Check gh auth status --active --hostname {host}."
            )
        })
}

async fn run_gh<T: serde::de::DeserializeOwned>(
    gh_bin: &Path,
    args: &[impl AsRef<OsStr>],
    operation: &str,
) -> Result<T, String> {
    let mut command = Command::new(gh_bin);
    command
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(COMMAND_TIMEOUT, command.output())
        .await
        .map_err(|_| format!("GitHub CLI timed out while {operation}."))?
        .map_err(|error| map_spawn_error(&error, operation))?;
    if !output.status.success() {
        return Err(format!(
            "GitHub CLI failed while {operation} ({}). Check authentication, repository access and rate limits.",
            output.status
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| format!("GitHub CLI returned invalid JSON while {operation}."))
}

fn map_spawn_error(error: &std::io::Error, operation: &str) -> String {
    if error.kind() == ErrorKind::NotFound {
        "Install GitHub CLI (gh) and make it available on PATH.".into()
    } else {
        format!(
            "Could not start GitHub CLI while {operation}: {}.",
            error.kind()
        )
    }
}
