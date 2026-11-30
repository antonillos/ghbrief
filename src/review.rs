use std::{
    collections::BTreeMap, ffi::OsStr, io::ErrorKind, path::Path, process::Stdio, time::Duration,
};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

const QUERY: &str = include_str!("review.graphql");
const COMMAND_TIMEOUT: Duration = Duration::from_secs(25);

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
    pub fn validate(&self, host: &str) -> Result<(), String> {
        let valid_segment = |name: &str| {
            !matches!(name, "" | "." | "..")
                && name.len() <= 100
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        if !valid_segment(&self.owner) || !valid_segment(&self.repo) || self.number <= 0 {
            return Err("Supply a GitHub owner, repository and positive PR number.".into());
        }
        if host.len() > 253
            || !host.contains('.')
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err("Supply a valid GitHub hostname.".into());
        }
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
        if cursors.iter().any(|cursor| cursor.is_some()) && self.expected_head_sha.is_none() {
            return Err("Supply expected_head_sha with a continuation cursor.".into());
        }
        if self
            .expected_head_sha
            .as_ref()
            .is_some_and(|sha| sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()))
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
    let host = input
        .host
        .as_deref()
        .unwrap_or("github.com")
        .to_ascii_lowercase();
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let initial_page = input.threads_cursor.is_none()
        && input.checks_cursor.is_none()
        && input.issues_cursor.is_none()
        && input.comments_cursor.is_none();
    let mut args = vec![
        "api".into(),
        "graphql".into(),
        "--hostname".into(),
        host.clone(),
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
        ("initial", initial_page),
        (
            "includeThreads",
            initial_page || input.threads_cursor.is_some(),
        ),
        (
            "includeChecks",
            initial_page || input.checks_cursor.is_some(),
        ),
        (
            "includeIssues",
            initial_page || input.issues_cursor.is_some(),
        ),
        (
            "includeComments",
            initial_page || input.comments_cursor.is_some(),
        ),
    ] {
        args.extend(["-F".into(), format!("{name}={include}")]);
    }
    for (name, cursor) in [
        ("threads", input.threads_cursor),
        ("checks", input.checks_cursor),
        ("issues", input.issues_cursor),
        ("comments", input.comments_cursor),
    ] {
        if let Some(cursor) = cursor {
            args.extend(["-f".into(), format!("{name}={cursor}")]);
        }
    }

    let response: Value = run_gh(gh_bin, &args, "reading PR review data").await?;
    if response["errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err("GitHub returned GraphQL errors while reading the PR. Check repository permissions and any continuation cursor.".into());
    }
    let data = &response["data"];
    if !data["viewer"]["login"]
        .as_str()
        .is_some_and(|user| user.eq_ignore_ascii_case(&login))
    {
        return Err(
            "GitHub API identity differs from the active gh account or could not be verified."
                .into(),
        );
    }
    let mut pull = data["repository"]["pullRequest"]
        .as_object()
        .cloned()
        .ok_or("Pull request is unavailable to the active gh account.")?;
    let head_sha = pull
        .get("headRefOid")
        .and_then(Value::as_str)
        .ok_or("GitHub did not return the PR head SHA.")?;
    if input
        .expected_head_sha
        .is_some_and(|expected| !head_sha.eq_ignore_ascii_case(&expected))
    {
        return Err("The PR head changed. Restart the review from its first page.".into());
    }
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
        comments.retain_mut(|comment| keep_comment(comment, &login));
    }
    let base_ref = pull.remove("baseRef").unwrap_or(Value::Null);
    let base_sha = &base_ref["target"]["oid"];
    if initial_page {
        let comparison = compare(
            gh_bin,
            &host,
            &input.owner,
            &input.repo,
            base_sha,
            &pull["headRefOid"],
        )
        .await;
        pull.insert("branchComparison".into(), comparison);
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
        let copilot = pull.remove("copilotReview").unwrap_or(Value::Null);
        let bot = pull.remove("copilotBotReview").unwrap_or(Value::Null);
        let latest = [&copilot["nodes"][0], &bot["nodes"][0]]
            .into_iter()
            .filter(|review| !review.is_null())
            .max_by_key(|review| review["submittedAt"].as_str())
            .cloned()
            .unwrap_or(Value::Null);
        pull.insert("copilotReview".into(), latest);
    }

    Ok(json!({ "host": host, "viewer": login, "pullRequest": pull }))
}

pub fn keep_comment(comment: &mut Value, viewer: &str) -> bool {
    let author_obj = &comment["author"];
    let author = author_obj["login"].as_str().unwrap_or_default();
    let is_bot = author_obj["__typename"] == "Bot" || author.ends_with("[bot]");
    let body = comment["body"].as_str().unwrap_or_default();
    let trimmed = body.trim();
    if is_single_line_slash_command(trimmed) {
        return false;
    }

    let is_dependabot = ["dependabot", "dependabot[bot]"]
        .iter()
        .any(|bot| author.eq_ignore_ascii_case(bot));
    if is_bot && !is_dependabot && !author.eq_ignore_ascii_case(viewer) {
        return false;
    }

    let mentions =
        body.split(|ch: char| !ch.is_ascii_alphanumeric() && !matches!(ch, '@' | '-' | '_'));
    let has_quote_or_comment_link = body.contains("#issuecomment-")
        || body.contains("#pullrequestreview-")
        || body.contains("#discussion_r")
        || body.lines().any(|line| line.trim_start().starts_with('>'));
    let relevant = author.eq_ignore_ascii_case(viewer)
        || is_dependabot
        || has_quote_or_comment_link
        || mentions
            .filter_map(|word| word.strip_prefix('@'))
            .any(|login| {
                login.eq_ignore_ascii_case("dependabot") || login.eq_ignore_ascii_case(viewer)
            });
    if relevant {
        if comment["isMinimized"] == true {
            let preview: String = body.chars().take(500).collect();
            if preview.len() < body.len() {
                comment["body"] = json!(preview);
                comment["bodyTruncated"] = json!(true);
            }
        }
        if let Some(map) = comment["author"].as_object_mut() {
            map.remove("__typename");
        }
    }
    relevant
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
        let outcome = match node["__typename"].as_str() {
            Some("CheckRun") if node["status"] == "COMPLETED" => node["conclusion"].as_str(),
            Some("StatusContext") => node["state"].as_str(),
            _ => None,
        };
        if let Some(outcome @ ("SKIPPED" | "SUCCESS")) = outcome {
            *summary.entry(outcome.to_owned()).or_default() += 1;
            return false;
        }
        true
    });
    checks["contexts"]["summary"] = json!(summary);
}

async fn compare(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    base: &Value,
    head: &Value,
) -> Value {
    let sha = |value: &Value| {
        value
            .as_str()
            .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
    };
    let (Some(base), Some(head)) = (sha(base), sha(head)) else {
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
        Ok(result) => json!({ "status": "available", "baseSha": base, "headSha": head,
            "aheadBy": result["aheadBy"], "behindBy": result["behindBy"],
            "compareStatus": result["compareStatus"],
            "mergeBaseSha": result["mergeBaseSha"] }),
        Err(message) => {
            json!({ "status": "unavailable", "baseSha": base, "headSha": head, "message": message })
        }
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
        .map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                "Install GitHub CLI (gh) and make it available on PATH.".into()
            } else {
                format!(
                    "Could not start GitHub CLI while {operation}: {}.",
                    error.kind()
                )
            }
        })?;
    if !output.status.success() {
        return Err(format!(
            "GitHub CLI failed while {operation} ({}). Check authentication, repository access and rate limits.",
            output.status
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| format!("GitHub CLI returned invalid JSON while {operation}."))
}
