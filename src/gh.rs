use std::{
    collections::BTreeMap, ffi::OsStr, io::ErrorKind, path::Path, process::Stdio, time::Duration,
};

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(25);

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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhoamiInput {
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedGhIdentity {
    pub host: String,
    pub active_login: String,
    pub api_viewer: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhIdentityError {
    pub code: &'static str,
    pub message: String,
    pub host: String,
    pub active_login: Option<String>,
    pub api_viewer: Option<String>,
}

pub async fn whoami_with_gh(input: WhoamiInput, gh_bin: &Path) -> Result<Value, String> {
    let identity = verify_gh_identity(input, gh_bin)
        .await
        .map_err(|error| error.message)?;
    Ok(json!({ "host": identity.host, "viewer": identity.api_viewer }))
}

pub async fn verify_gh_identity(
    input: WhoamiInput,
    gh_bin: &Path,
) -> Result<VerifiedGhIdentity, GhIdentityError> {
    let host = normalize_host(input.host.as_deref());
    if !is_valid_hostname(&host) {
        return Err(identity_error(
            "invalid_github_host",
            "Supply a valid GitHub hostname.",
            host,
            None,
            None,
        ));
    }
    let active_login = active_login(gh_bin, &host).await.map_err(|message| {
        identity_error("gh_identity_unverified", message, host.clone(), None, None)
    })?;
    let api_viewer = verify_api_viewer(gh_bin, &host, &active_login).await?;
    Ok(VerifiedGhIdentity {
        host,
        active_login,
        api_viewer,
    })
}

async fn verify_api_viewer(
    gh_bin: &Path,
    host: &str,
    active_login: &str,
) -> Result<String, GhIdentityError> {
    let args = [
        "api",
        "graphql",
        "--hostname",
        host,
        "-f",
        "query={ viewer { login } }",
    ];
    let response: Value = run_gh(gh_bin, &args, "reading GitHub API identity")
        .await
        .map_err(|message| {
            identity_error(
                "github_api_unavailable",
                message,
                host.to_owned(),
                Some(active_login.to_owned()),
                None,
            )
        })?;
    if response["errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(identity_error(
            "github_api_unavailable",
            "GitHub returned GraphQL errors while reading GitHub API identity. Check repository permissions and any continuation cursor.",
            host.to_owned(),
            Some(active_login.to_owned()),
            None,
        ));
    }
    let Some(api_viewer) = response["data"]["viewer"]["login"].as_str() else {
        return Err(identity_error(
            "github_api_identity_unverified",
            "GitHub API identity differs from the active gh account or could not be verified.",
            host.to_owned(),
            Some(active_login.to_owned()),
            None,
        ));
    };
    if !api_viewer.eq_ignore_ascii_case(active_login) {
        return Err(identity_error(
            "active_gh_api_identity_mismatch",
            "GitHub API identity differs from the active gh account or could not be verified.",
            host.to_owned(),
            Some(active_login.to_owned()),
            Some(api_viewer.to_owned()),
        ));
    }
    Ok(api_viewer.to_owned())
}

fn identity_error(
    code: &'static str,
    message: impl Into<String>,
    host: String,
    active_login: Option<String>,
    api_viewer: Option<String>,
) -> GhIdentityError {
    GhIdentityError {
        code,
        message: message.into(),
        host,
        active_login,
        api_viewer,
    }
}

pub fn normalize_host(host: Option<&str>) -> String {
    host.unwrap_or("github.com").to_ascii_lowercase()
}

pub fn validate_repo_target(owner: &str, repo: &str, host: &str) -> Result<(), String> {
    if !is_valid_repo_segment(owner) || !is_valid_repo_segment(repo) {
        return Err("Supply a valid GitHub owner and repository.".into());
    }
    if !is_valid_hostname(host) {
        return Err("Supply a valid GitHub hostname.".into());
    }
    Ok(())
}

pub fn validate_optional_cursor(cursor: Option<&str>) -> Result<(), String> {
    if cursor.is_some_and(|c| c.is_empty() || c.len() > 1024) {
        return Err("Supply a cursor returned by the corresponding section.".into());
    }
    Ok(())
}

pub fn is_valid_repo_segment(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name.len() <= 100
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub fn is_valid_hostname(host: &str) -> bool {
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

pub fn is_valid_full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn normalize_actor_login(author: &mut Value) {
    let is_bot = author["__typename"] == "Bot";
    if let Some(map) = author.as_object_mut() {
        map.remove("__typename");
        if is_bot
            && let Some(login) = map.get("login").and_then(Value::as_str)
            && !login.ends_with("[bot]")
        {
            map.insert("login".into(), json!(format!("{login}[bot]")));
        }
    }
}

pub async fn compare_commits(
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

pub async fn active_login(gh_bin: &Path, host: &str) -> Result<String, String> {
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

pub fn verify_graphql_viewer<'a>(
    response: &'a Value,
    expected_login: &str,
    context: &str,
) -> Result<&'a Value, String> {
    if response["errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(format!(
            "GitHub returned GraphQL errors while {context}. Check repository permissions and any continuation cursor."
        ));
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
    Ok(data)
}

pub async fn run_gh<T: DeserializeOwned>(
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
        return Err(command_failure(&output, operation));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| format!("GitHub CLI returned invalid JSON while {operation}."))
}

pub async fn run_gh_text(
    gh_bin: &Path,
    args: &[impl AsRef<OsStr>],
    operation: &str,
) -> Result<String, String> {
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
        return Err(command_failure(&output, operation));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Strip a leading Actions log timestamp such as
/// `2026-11-30T20:28:42.1924695Z ` (28 characters plus one space) and the BOM
/// GitHub prepends to the first line.
pub fn log_body(line: &str) -> &str {
    let without_bom = line.trim_start_matches('\u{feff}');
    without_bom
        .split_once(' ')
        .filter(|(prefix, _)| is_actions_timestamp(prefix.as_bytes()))
        .map_or(without_bom, |(_, body)| body)
}

fn is_actions_timestamp(prefix: &[u8]) -> bool {
    let Some((date_time, fraction)) = prefix
        .strip_suffix(b"Z")
        .and_then(|utc| utc.split_at_checked(19))
    else {
        return false;
    };
    date_time
        .iter()
        .enumerate()
        .all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            10 => *byte == b'T',
            13 | 16 => *byte == b':',
            _ => byte.is_ascii_digit(),
        })
        && (fraction.is_empty()
            || fraction.strip_prefix(b".").is_some_and(|digits| {
                (1..=9).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit)
            }))
}

pub(crate) fn command_failure(output: &std::process::Output, operation: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let hint = if stderr.contains("HTTP 403") {
        "GitHub returned 403 Forbidden. Check permissions and rate limits."
    } else if stderr.contains("HTTP 404") {
        "GitHub returned 404 Not Found. The resource may be missing or inaccessible."
    } else if stderr.contains("no such host") {
        "Check DNS and network access from the ghbrief environment."
    } else if stderr.contains("required scopes") && stderr.contains("['read:project']") {
        "GitHub Projects data requires the read:project scope on the active gh credential."
    } else {
        "Check authentication, repository access and rate limits."
    };
    format!(
        "GitHub CLI failed while {operation} ({}). {hint}",
        output.status
    )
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

/// Clamp UTF-8 `text` to a byte budget minus the marker suffix, then append
/// the marker. Shared by CI log evidence and PR diff compaction.
pub fn clamp_utf8(text: &str, budget: usize, suffix: &str) -> String {
    if text.len() <= budget {
        return text.to_owned();
    }
    let mut limit = budget.saturating_sub(suffix.len());
    while !text.is_char_boundary(limit) {
        limit -= 1;
    }
    format!("{}{suffix}", &text[..limit])
}
