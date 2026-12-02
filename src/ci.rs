use std::{collections::BTreeMap, path::Path};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::gh::{
    active_login, clamp_utf8, log_body, normalize_host, run_gh, run_gh_text, validate_repo_target,
    verify_graphql_viewer,
};

const QUERY: &str = include_str!("ci.graphql");

/// Byte budget per extracted block so replies stay compact on long logs.
pub(crate) const BLOCK_LIMIT: usize = 12000;
/// Log lines kept around each matched error signature.
pub(crate) const ERROR_CONTEXT_LINES: usize = 2;
/// Maximum error matches reported per failing job.
pub(crate) const ERROR_MATCH_LIMIT: usize = 10;
/// Maximum exception message blocks reported per failing job.
pub(crate) const EXCEPTION_BLOCK_LIMIT: usize = 6;
/// Maximum attempts kept per failing job name, most recent first.
const MAX_ATTEMPTS: u32 = 10;
/// Attempt count used when the caller omits `attempts`.
const DEFAULT_ATTEMPTS: u32 = 3;
/// Defensive reading cap for one job log.
pub(crate) const LOG_LINE_LIMIT: usize = 40_000;
/// Conclusions treated as failures for the job's latest attempt.
pub(crate) const FAILING_CONCLUSIONS: &[&str] =
    &["FAILURE", "TIMED_OUT", "STARTUP_FAILURE", "CANCELLED"];

/// Default substring filters applied to log lines without their timestamp.
const DEFAULT_PATTERNS: &[&str] = &[
    "Cannot decode",
    "Expected field name not found",
    "BUILD FAILURE",
    "Failing scenarios",
    ">>> failed features",
    "<<< FAILURE",
    "AssertionFailedError",
    "[ERROR]",
    "Process completed with exit code",
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiFailuresInput {
    pub owner: String,
    pub repo: String,
    /// Pull request number.
    /// @format int32 @integer
    pub number: i64,
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
    /// How many recent attempts of each failing job to include. Defaults to 3.
    /// @format int32 @integer
    pub attempts: Option<u32>,
    /// Replaces the default substring filters matched against log lines
    /// without the timestamp prefix. Supply between 1 and 10 entries.
    pub error_patterns: Option<Vec<String>>,
}

impl CiFailuresInput {
    pub fn validate(&self, host: &str) -> Result<(), String> {
        validate_repo_target(&self.owner, &self.repo, host)?;
        if let Some(attempts) = self.attempts
            && !(1..=MAX_ATTEMPTS).contains(&attempts)
        {
            return Err(format!("Supply attempts between 1 and {MAX_ATTEMPTS}."));
        }
        if let Some(patterns) = &self.error_patterns {
            validate_patterns(patterns)?;
        }
        Ok(())
    }
}

/// Extraction parameters shared by every CI access path: the pull request
/// tool uses only `patterns`, while the run and job tools raise `line_cap`,
/// `context_lines` or `head_lines`. The defaults equal the extraction
/// constants, so pull request evidence is byte-for-byte unchanged.
pub(crate) struct EvidenceOptions {
    pub(crate) patterns: Option<Vec<String>>,
    pub(crate) line_cap: usize,
    pub(crate) context_lines: usize,
    pub(crate) head_lines: usize,
}

impl EvidenceOptions {
    pub(crate) fn with_patterns(patterns: Option<Vec<String>>) -> Self {
        Self {
            patterns,
            line_cap: LOG_LINE_LIMIT,
            context_lines: ERROR_CONTEXT_LINES,
            head_lines: 0,
        }
    }
}

pub(crate) fn validate_patterns(patterns: &[String]) -> Result<(), String> {
    if patterns.is_empty() || patterns.len() > 10 {
        return Err("Supply between 1 and 10 error_patterns.".into());
    }
    if patterns.iter().any(|pattern| pattern.trim().is_empty()) {
        return Err("Supply non-empty error_patterns entries.".into());
    }
    Ok(())
}

pub async fn ci_failures(input: CiFailuresInput) -> Result<Value, String> {
    ci_failures_with_gh(input, Path::new("gh")).await
}

pub async fn ci_failures_with_gh(input: CiFailuresInput, gh_bin: &Path) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let response: Value = run_gh(
        gh_bin,
        &graphql_args(&input, &host),
        "reading pull request checks",
    )
    .await?;
    let data = verify_graphql_viewer(&response, &login, "reading pull request checks")?;
    let pull = &data["repository"]["pullRequest"];
    let commit = &pull["commit"]["nodes"][0]["commit"];
    if !commit["oid"].is_string() {
        return Err("Pull request head commit is unavailable.".into());
    }
    assemble_reply(&input, gh_bin, &host, &login, pull, commit).await
}

fn graphql_args(input: &CiFailuresInput, host: &str) -> Vec<String> {
    vec![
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
    ]
}

async fn assemble_reply(
    input: &CiFailuresInput,
    gh_bin: &Path,
    host: &str,
    login: &str,
    pull: &Value,
    commit: &Value,
) -> Result<Value, String> {
    let suites = commit["checkSuites"]["nodes"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let more_suites = commit["checkSuites"]["pageInfo"]["hasNextPage"] == true;
    let more_runs = suites
        .iter()
        .any(|suite| suite["checkRuns"]["pageInfo"]["hasNextPage"] == true);
    let jobs = flatten_check_runs(suites);
    let failing = select_failing_attempts(&jobs, input.attempts.unwrap_or(DEFAULT_ATTEMPTS));
    let mut reply = json!({
        "host": host,
        "viewer": login,
        "pullRequest": pr_head(pull, commit, input.number),
        "failingJobs": failing,
        "hasMoreSuites": more_suites,
        "hasMoreCheckRuns": more_runs,
    });
    if failing.is_empty() {
        reply["message"] = json!(if more_suites || more_runs {
            "No failed jobs found in the returned checks. Some checks were not inspected."
        } else {
            "No failed jobs found on the head commit check suites."
        });
        return Ok(reply);
    }
    reply["jobLogs"] = json!(
        collect_job_logs(
            gh_bin,
            host,
            &input.owner,
            &input.repo,
            &failing,
            &input.error_patterns,
        )
        .await
    );
    Ok(reply)
}

fn pr_head(pull: &Value, commit: &Value, number: i64) -> Value {
    json!({
        "number": number,
        "url": pull["url"],
        "headRefName": pull["headRefName"],
        "headRefOid": commit["oid"],
    })
}

/// Flatten every check run of every check suite, attaching the workflow run
/// id shared by the suite so REST calls can target one job directly. Suites
/// without a workflow run keep no id and cannot produce job log evidence.
fn flatten_check_runs(suites: &[Value]) -> Vec<Value> {
    let mut jobs = Vec::new();
    for suite in suites {
        append_suite_jobs(&mut jobs, suite);
    }
    jobs
}

fn append_suite_jobs(jobs: &mut Vec<Value>, suite: &Value) {
    let run = &suite["workflowRun"];
    for check in suite["checkRuns"]["nodes"].as_array().into_iter().flatten() {
        let mut job = check.clone();
        if let Some(map) = job.as_object_mut() {
            map.insert("suiteConclusion".into(), suite["conclusion"].clone());
            map.insert("checkSuiteId".into(), suite["id"].clone());
            map.insert("appId".into(), suite["app"]["id"].clone());
            map.insert("workflowId".into(), run["workflow"]["id"].clone());
            if let Some(run_id) = run["databaseId"].as_i64() {
                map.insert("workflowRunId".into(), json!(run_id));
                map.insert("runAttempt".into(), json!(run["runAttempt"]));
                map.insert("runNumber".into(), run["runNumber"].clone());
            }
        }
        jobs.push(job);
    }
}

/// Group checks by source and job name. Keep the newest `attempts` for jobs
/// whose latest attempt ended in a failing conclusion.
fn select_failing_attempts(jobs: &[Value], attempts: u32) -> Vec<Value> {
    let grouped = group_jobs(jobs);
    let mut failing = Vec::new();
    for attempts_of_name in grouped.into_values() {
        if latest_is_failing(&attempts_of_name) {
            failing.extend(recent_attempts(attempts_of_name, attempts));
        }
    }
    failing
}

fn group_jobs(jobs: &[Value]) -> BTreeMap<(&str, &str, &str), Vec<Value>> {
    let mut grouped = BTreeMap::<_, Vec<Value>>::new();
    for job in jobs {
        let source = ["workflowId", "checkSuiteId", "appId"]
            .into_iter()
            .find_map(|key| job[key].as_str().map(|value| (key, value)))
            .unwrap_or_default();
        let name = job["name"].as_str().unwrap_or_default();
        grouped
            .entry((source.0, source.1, name))
            .or_default()
            .push(job.clone());
    }
    grouped
}

fn latest_is_failing(attempts: &[Value]) -> bool {
    let latest = newest_first(attempts).first().cloned().unwrap_or_default();
    conclusion_is_failing(&latest)
}

/// A run counts as failing when its own conclusion fails or, for completed
/// suites whose workflow run vanished (aggregated checks), the suite failed.
fn conclusion_is_failing(job: &Value) -> bool {
    if FAILING_CONCLUSIONS.contains(&job["conclusion"].as_str().unwrap_or_default()) {
        return true;
    }
    job["conclusion"].is_null()
        && job["status"].as_str() == Some("COMPLETED")
        && job["suiteConclusion"].as_str() == Some("FAILURE")
}

fn recent_attempts(mut attempts: Vec<Value>, limit: u32) -> Vec<Value> {
    attempts = newest_first(&attempts);
    attempts.truncate(limit as usize);
    attempts
}

fn newest_first(attempts: &[Value]) -> Vec<Value> {
    let mut sorted: Vec<Value> = attempts.to_vec();
    sorted.sort_unstable_by(|a, b| {
        let rank = |job: &Value| (job["runNumber"].as_u64(), job["runAttempt"].as_u64());
        rank(b)
            .cmp(&rank(a))
            .then_with(|| b["startedAt"].as_str().cmp(&a["startedAt"].as_str()))
            .then_with(|| b["databaseId"].as_i64().cmp(&a["databaseId"].as_i64()))
            .then_with(|| b["completedAt"].as_str().cmp(&a["completedAt"].as_str()))
    });
    sorted
}

/// Download each failing job's log via REST and extract in-process evidence:
/// the final test summary, the delimited failure block, and error matches.
async fn collect_job_logs(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    jobs: &[Value],
    patterns: &Option<Vec<String>>,
) -> Vec<Value> {
    let mut logs = Vec::new();
    for job in jobs {
        let Some(job_id) = job["databaseId"].as_i64() else {
            continue;
        };
        logs.push(job_log_entry(gh_bin, host, owner, repo, job, job_id, patterns).await);
    }
    logs
}

/// Download each failing job's log via the REST endpoint when it succeeds
/// directly; when the failing check is an aggregate without its own log,
/// resolve the real underlying run from the check's details URL and the
/// workflow run's jobs, then extract the same evidence.
async fn job_log_entry(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    job: &Value,
    job_id: i64,
    patterns: &Option<Vec<String>>,
) -> Value {
    job_log_entry_with(
        gh_bin,
        host,
        owner,
        repo,
        job,
        job_id,
        &EvidenceOptions::with_patterns(patterns.clone()),
    )
    .await
}

/// Variant of `job_log_entry` for access paths that tune the extraction
/// limits; the caller projects the job's own fields when it needs them.
pub(crate) async fn job_log_entry_with(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    job: &Value,
    job_id: i64,
    options: &EvidenceOptions,
) -> Value {
    let (availability, evidence, resolved_run) =
        match fetch_job_log(gh_bin, host, owner, repo, job, job_id).await {
            JobLogText::Direct(text) => {
                ("available", extract_log_evidence_with(&text, options), None)
            }
            JobLogText::Resolved { run_id, text } => (
                "available",
                extract_log_evidence_with(&text, options),
                Some(run_id),
            ),
            JobLogText::Unavailable(message) => ("unavailable", json!({ "error": message }), None),
        };
    let mut entry = json!({
        "jobId": job_id,
        "jobName": job["name"],
        "runAttempt": job
            .get("runAttempt")
            .filter(|value| !value.is_null())
            .map_or_else(|| job["run_attempt"].clone(), Value::to_owned),
        "logAvailability": availability,
        "evidence": evidence,
    });
    if let Some(run_id) = resolved_run {
        entry["resolvedFromDetailsUrl"] = json!(run_id);
    }
    entry
}

/// The log text obtained for one job, either directly or through the
/// details-URL fallback for aggregate checks without their own log.
enum JobLogText {
    Direct(String),
    Resolved { run_id: i64, text: String },
    Unavailable(String),
}

/// Download one job's log, falling back to the underlying run's first
/// failing job when the check is an aggregate without its own log.
async fn fetch_job_log(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    job: &Value,
    job_id: i64,
) -> JobLogText {
    let args = log_args(host, owner, repo, job_id);
    match run_gh_text(gh_bin, &args, "downloading the failing job log").await {
        Ok(text) => JobLogText::Direct(text),
        Err(message) => match fallback_run_log(gh_bin, host, owner, repo, job).await {
            Some((run_id, text)) => JobLogText::Resolved { run_id, text },
            None => JobLogText::Unavailable(message),
        },
    }
}

/// When the failing check is an aggregate without its own log, its details
/// URL names the underlying workflow run; fetch that run's jobs and download
/// the first failing job's log instead.
async fn fallback_run_log(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    job: &Value,
) -> Option<(i64, String)> {
    let details = job["detailsUrl"].as_str()?;
    let run_id = details.rsplit('/').next()?.parse::<i64>().ok()?;
    let args = [
        "api".to_owned(),
        "--hostname".to_owned(),
        host.to_owned(),
        format!("repos/{owner}/{repo}/actions/runs/{run_id}/jobs?per_page=100"),
    ];
    let listing: Value = run_gh(gh_bin, &args, "listing the underlying run jobs")
        .await
        .ok()?;
    let failing = listing["jobs"].as_array()?.iter().find(|candidate| {
        let conclusion = candidate["conclusion"].as_str().unwrap_or_default();
        FAILING_CONCLUSIONS.contains(&conclusion.to_ascii_uppercase().as_str())
    })?;
    let fallback_id = failing["id"].as_i64()?;
    let args = log_args(host, owner, repo, fallback_id);
    let text = run_gh_text(gh_bin, &args, "downloading the underlying job log")
        .await
        .ok()?;
    Some((run_id, text))
}

fn log_args(host: &str, owner: &str, repo: &str, job_id: i64) -> Vec<String> {
    vec![
        "api".into(),
        "--hostname".into(),
        host.to_owned(),
        "--allow-escape-sequences".into(),
        format!("repos/{owner}/{repo}/actions/jobs/{job_id}/logs"),
    ]
}

/// Variant of `extract_log_evidence` for access paths that tune the line
/// cap, context width or head section.
pub(crate) fn extract_log_evidence_with(text: &str, options: &EvidenceOptions) -> Value {
    let omitted = text.lines().count().saturating_sub(options.line_cap);
    let lines: Vec<&str> = text.lines().skip(omitted).collect();
    let mut evidence = json!({
        "omittedLogLines": omitted,
        "summary": test_summary(&lines, omitted),
        "failureBlock": delimited_failure_block(&lines, omitted),
        "errorMatches": error_matches(&lines, active_patterns(&options.patterns), omitted, options.context_lines),
        "exceptions": exception_blocks(&lines, omitted),
    });
    if options.head_lines > 0 {
        evidence["head"] = json!(head_lines(text, options.head_lines));
    }
    evidence
}

/// Keep the first `limit` log lines with original line numbers for the
/// single job path, so a caller can read a job's setup section on demand.
fn head_lines(text: &str, limit: usize) -> Value {
    let mut lines = text.lines();
    let kept: Vec<String> = lines
        .by_ref()
        .take(limit)
        .map(|line| log_body(line).to_owned())
        .collect();
    let kept_count = kept.len();
    json!({
        "startLine": usize::from(kept_count > 0),
        "endLine": kept_count,
        "hasMore": lines.next().is_some(),
        "text": kept,
    })
}

fn active_patterns(patterns: &Option<Vec<String>>) -> Vec<String> {
    match patterns {
        Some(custom) => custom.clone(),
        None => DEFAULT_PATTERNS.iter().map(|p| (*p).to_owned()).collect(),
    }
}

/// Keep the last complete test summary: the latest `scenarios:` line and the
/// `features:` line that precedes it, matching runners like Karate or Surefire.
fn test_summary(lines: &[&str], omitted: usize) -> Value {
    let Some(scenario_at) = (0..lines.len())
        .rev()
        .find(|&i| log_body(lines[i]).starts_with("scenarios:"))
    else {
        return Value::Null;
    };
    let feature_at = (0..scenario_at)
        .rev()
        .find(|&i| log_body(lines[i]).starts_with("features:"));
    match feature_at {
        Some(feature_at) => json!({
            "lineNumber": omitted + scenario_at + 1,
            "text": [log_body(lines[feature_at]), log_body(lines[scenario_at])],
        }),
        None => json!({
            "lineNumber": omitted + scenario_at + 1,
            "text": [log_body(lines[scenario_at])],
        }),
    }
}

/// Return the last delimited block such as `>>> failed features:` ... `<<<`.
fn delimited_failure_block(lines: &[&str], omitted: usize) -> Value {
    let Some((start, marker)) = last_block_start(lines) else {
        return Value::Null;
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| log_body(line) == "<<<")
        .map(|offset| start + 1 + offset)
        .unwrap_or_else(|| (lines.len() - 1).min(start + 20));
    let clipped: Vec<String> = lines[start..=end]
        .iter()
        .map(|line| log_body(line).to_owned())
        .collect();
    json!({
        "startLine": omitted + start + 1,
        "endLine": omitted + end + 1,
        "marker": marker,
        "text": clipped_block(&clipped),
    })
}

fn last_block_start(lines: &[&str]) -> Option<(usize, String)> {
    (0..lines.len())
        .rev()
        .filter_map(|i| block_marker(lines[i]).map(|marker| (i, marker)))
        .next()
}

fn block_marker(line: &str) -> Option<String> {
    let body = log_body(line);
    body.starts_with(">>>")
        .then(|| body.trim_start_matches(">>>").trim().to_owned())
}

fn clipped_block(lines: &[String]) -> String {
    clamp_utf8(&lines.join("\n"), BLOCK_LIMIT, "\n... (truncated)")
}

/// Report up to `ERROR_MATCH_LIMIT` matches for the active filters, each with
/// body, line number and a few context lines around the signature.
fn error_matches(lines: &[&str], patterns: Vec<String>, omitted: usize, context: usize) -> Value {
    let mut matches = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if matches.len() >= ERROR_MATCH_LIMIT {
            break;
        }
        if let Some(matched) = matched_pattern(log_body(line), &patterns) {
            matches.push(json!({
                "lineNumber": omitted + index + 1,
                "matched": matched,
                "text": log_body(line),
                "context": context_around(lines, index, context),
            }));
        }
    }
    json!(matches)
}

fn matched_pattern(body: &str, patterns: &[String]) -> Option<String> {
    patterns
        .iter()
        .find(|pattern| body.contains(pattern.as_str()))
        .cloned()
}

fn context_around(lines: &[&str], index: usize, context: usize) -> Vec<String> {
    let start = index.saturating_sub(context);
    let end = (index + context).min(lines.len().saturating_sub(1));
    lines[start..=end]
        .iter()
        .map(|line| log_body(line).to_owned())
        .collect()
}

/// Capture the most recent exception blocks with their stacks: a line naming
/// an exception type (optionally preceded by `Caused by:` chains) opens a
/// block that runs until stack frames stop. These carry the full message —
/// such as a truncated topic or consumer-group name — that single-line
/// signature matches cut off.
fn exception_blocks(lines: &[&str], omitted: usize) -> Value {
    let headers = exception_headers(lines);
    if headers.is_empty() {
        return json!([]);
    }
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    for &start in headers.iter().rev() {
        if blocks.last().is_some_and(|(first, _)| *first <= start) {
            continue;
        }
        // Cap an older block before the newer one already collected so a
        // marker-bearing line shared with the newer block is not duplicated.
        let end = match blocks.last() {
            Some(&(first, _)) => exception_end(lines, start).min(first.saturating_sub(1)),
            None => exception_end(lines, start),
        };
        blocks.push((start, end));
        if blocks.len() >= EXCEPTION_BLOCK_LIMIT {
            break;
        }
    }
    blocks.reverse();
    let rendered: Vec<Value> = blocks
        .into_iter()
        .map(|(start, end)| {
            let text: Vec<String> = lines[start..=end]
                .iter()
                .map(|line| log_body(line).to_owned())
                .collect();
            json!({
                "startLine": omitted + start + 1,
                "endLine": omitted + end + 1,
                "text": clipped_block(&text),
            })
        })
        .collect();
    json!(rendered)
}

fn exception_headers(lines: &[&str]) -> Vec<usize> {
    (0..lines.len())
        .filter(|&index| is_exception_header(log_body(lines[index])))
        .collect()
}

fn is_exception_header(body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.starts_with("Caused by:") {
        return true;
    }
    // A real exception header names a class-qualified type — `foo.BarException:
    // message` — with no spaces before the colon. Loose "Error" mentions in
    // logs (retry lines, flag dumps) never qualify.
    let Some((type_part, _)) = trimmed.split_once(": ") else {
        return false;
    };
    if type_part.contains(' ') {
        return false;
    }
    type_part.contains('.')
        && EXCEPTION_MARKERS
            .iter()
            .any(|marker| type_part.ends_with(marker))
}

/// A block ends at the last contiguous stack frame (`at ...`), `Caused by`
/// link or suppressed marker greedily reachable from the header.
fn exception_end(lines: &[&str], header: usize) -> usize {
    let mut end = header;
    for (offset, line) in lines[header..].iter().enumerate() {
        let body = log_body(line);
        let trimmed = body.trim();
        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with("\tat ")
            || trimmed.starts_with("at ")
            || trimmed.starts_with("Caused by:")
            || trimmed.starts_with("... ")
            || trimmed.starts_with('\t')
            || exception_marker_tail(trimmed)
        {
            end = header + offset;
            continue;
        }
        break;
    }
    end
}

fn exception_marker_tail(trimmed: &str) -> bool {
    EXCEPTION_MARKERS
        .iter()
        .any(|marker| trimmed.contains(marker))
}

const EXCEPTION_MARKERS: &[&str] = &[
    "Exception",
    "PolyglotException",
    "Error",
    "FAILED",
    "AssertionFailedError",
];
