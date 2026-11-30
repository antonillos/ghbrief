use std::{collections::BTreeMap, io::ErrorKind, process::Stdio, time::Duration};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

const QUERY: &str = include_str!("review.graphql");
const COMMAND_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewInput {
    owner: String,
    repo: String,
    number: i32,
    /// GitHub hostname. Defaults to github.com.
    host: Option<String>,
    /// Continue the reviewThreads section.
    threads_cursor: Option<String>,
    /// Continue the checks.contexts section.
    checks_cursor: Option<String>,
    /// Continue the closingIssuesReferences section.
    issues_cursor: Option<String>,
    /// Pin follow-up pages to the headRefOid returned on the first page.
    expected_head_sha: Option<String>,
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
    fn validate(&self, host: &str) -> Result<(), String> {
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
    let host = input
        .host
        .as_deref()
        .unwrap_or("github.com")
        .to_ascii_lowercase();
    input.validate(&host)?;
    let login = active_login(&host).await?;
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
    for (name, cursor) in [
        ("threads", input.threads_cursor),
        ("checks", input.checks_cursor),
        ("issues", input.issues_cursor),
    ] {
        if let Some(cursor) = cursor {
            args.extend(["-f".into(), format!("{name}={cursor}")]);
        }
    }

    let response: Value = run_gh(&args, "reading PR review data").await?;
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
    let head_commit = pull.remove("head").unwrap_or(Value::Null);
    let commit = &head_commit["nodes"][0]["commit"];
    if !commit.is_null() && commit["oid"] != pull["headRefOid"] {
        return Err("GitHub returned checks for a different PR head. Retry the review.".into());
    }
    pull.insert("checks".into(), commit["statusCheckRollup"].clone());
    if let Some(threads) = pull
        .get_mut("reviewThreads")
        .and_then(|section| section["nodes"].as_array_mut())
    {
        threads.retain(|thread| thread["isResolved"] == false);
    }
    let review = pull.remove("viewerReview").unwrap_or(Value::Null);
    pull.insert("viewerReview".into(), review["nodes"][0].clone());

    Ok(json!({ "host": host, "viewer": login, "pullRequest": pull }))
}

async fn active_login(host: &str) -> Result<String, String> {
    let args = [
        "auth",
        "status",
        "--active",
        "--hostname",
        host,
        "--json",
        "hosts",
    ];
    let mut status: AuthStatus = run_gh(&args, "checking the active account").await?;
    status.hosts.remove(host).unwrap_or_default().into_iter()
        .find(|account| account.active && account.error.is_none() && !account.login.is_empty())
        .map(|account| account.login)
        .ok_or_else(|| format!("No usable active gh account for {host}. Check gh auth status --active --hostname {host}."))
}

async fn run_gh<T: serde::de::DeserializeOwned>(
    args: &[impl AsRef<std::ffi::OsStr>],
    operation: &str,
) -> Result<T, String> {
    let mut command = Command::new("gh");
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
