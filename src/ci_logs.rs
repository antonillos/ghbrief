use std::path::Path;

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ci::{EvidenceOptions, LOG_LINE_LIMIT, job_log_entry_with};
use crate::gh::{active_login, normalize_host, run_gh, validate_repo_target};

/// Maximum attempts kept per job name in the run digest, newest first.
const MAX_ATTEMPTS: u32 = 10;
/// Maximum number of 100-job pages fetched for one run digest.
const JOB_PAGE_LIMIT: usize = 3;
/// GitHub maximum page size for the run jobs listing.
const PAGE_SIZE: usize = 100;
/// Maximum range accepted for a requested run attempt.
const MAX_RUN_ATTEMPT: u32 = 100;
/// Defaults copied from the shared extraction constants so overrides stay
/// optional and the run/job replies use the standard budgets.
const DEFAULT_CONTEXT_LINES: usize = 2;
const MAX_CONTEXT_LINES: u32 = 10;
const DEFAULT_HEAD_LINES: usize = 0;
const MAX_HEAD_LINES: u32 = 2_000;
const MIN_LOG_LINE_LIMIT: u32 = 1_000;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiLogsInput {
    pub owner: String,
    pub repo: String,
    /// Workflow run id, optionally `run_id/attempt` to read a specific
    /// attempt; without the attempt suffix the latest attempt is read.
    /// Mutually exclusive with `job_id`; one of the two must be supplied.
    pub workflow_run_id: Option<String>,
    /// Single job id. Mutually exclusive with `workflow_run_id`.
    /// @format int64 @integer
    pub job_id: Option<i64>,
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
    /// Replaces the default substring filters matched against log lines
    /// without the timestamp prefix. Supply between 1 and 10 entries.
    pub error_patterns: Option<Vec<String>>,
    /// Include successful jobs' evidence too. Workflow run path only.
    pub include_successful_jobs: Option<bool>,
    /// Overrides the 40,000-line reading cap for one log. Supply between
    /// 1000 and 40000.
    /// @format int32 @integer
    pub log_line_limit: Option<u32>,
    /// Overrides the 2 context lines kept around each error match. Supply
    /// between 0 and 10.
    /// @format int32 @integer
    pub error_context_lines: Option<u32>,
    /// Keep the first `head_lines` log lines in the evidence `head` section.
    /// Single job path only. Supply between 1 and 2000.
    /// @format int32 @integer
    pub head_lines: Option<u32>,
    /// Download the log of this run attempt instead of the job record's own
    /// attempt, resolving the same job name there. Single job path only.
    /// @format int32 @integer
    pub run_attempt: Option<u32>,
}

/// The selector chosen by exactly one of the identifying inputs.
#[derive(Debug, PartialEq, Eq)]
enum CiLogsTarget {
    Run { run_id: i64, attempt: Option<u32> },
    Job(i64),
}

impl CiLogsInput {
    pub fn validate(&self, host: &str) -> Result<(), String> {
        validate_repo_target(&self.owner, &self.repo, host)?;
        let target = self.target()?;
        self.validate_options(target)
    }

    /// Select run vs job access: exactly one identifier must be set.
    fn target(&self) -> Result<CiLogsTarget, String> {
        match (&self.workflow_run_id, self.job_id) {
            (Some(spec), None) => parse_run_spec(spec),
            (None, Some(job_id)) => Ok(CiLogsTarget::Job(job_id)),
            _ => Err("Supply exactly one of workflow_run_id or job_id.".into()),
        }
    }

    fn validate_options(&self, target: CiLogsTarget) -> Result<(), String> {
        if !matches!(target, CiLogsTarget::Job(_)) {
            reject_misplaced(
                self.head_lines.is_some(),
                "head_lines",
                "the single job path",
            )?;
            reject_misplaced(
                self.run_attempt.is_some(),
                "run_attempt",
                "the single job path",
            )?;
        }
        validate_line_cap(self.log_line_limit)?;
        validate_context_lines(self.error_context_lines)?;
        validate_head_lines(self.head_lines)?;
        validate_run_attempt(self.run_attempt)
    }
}

fn reject_misplaced(set: bool, field: &str, applies_to: &str) -> Result<(), String> {
    if set {
        return Err(format!("{field} applies only to {applies_to}."));
    }
    Ok(())
}

fn validate_line_cap(limit: Option<u32>) -> Result<(), String> {
    if limit.is_some_and(|limit| !(MIN_LOG_LINE_LIMIT..=LOG_LINE_LIMIT as u32).contains(&limit)) {
        return Err(format!(
            "Supply log_line_limit between {MIN_LOG_LINE_LIMIT} and {LOG_LINE_LIMIT}."
        ));
    }
    Ok(())
}

fn validate_context_lines(lines: Option<u32>) -> Result<(), String> {
    if lines.is_some_and(|lines| lines > MAX_CONTEXT_LINES) {
        return Err(format!(
            "Supply error_context_lines between 0 and {MAX_CONTEXT_LINES}."
        ));
    }
    Ok(())
}

fn validate_head_lines(lines: Option<u32>) -> Result<(), String> {
    if lines.is_some_and(|lines| lines == 0 || lines > MAX_HEAD_LINES) {
        return Err(format!("Supply head_lines between 1 and {MAX_HEAD_LINES}."));
    }
    Ok(())
}

fn validate_run_attempt(attempt: Option<u32>) -> Result<(), String> {
    if attempt.is_some_and(|attempt| attempt == 0 || attempt > MAX_RUN_ATTEMPT) {
        return Err(format!(
            "Supply run_attempt between 1 and {MAX_RUN_ATTEMPT}."
        ));
    }
    Ok(())
}

/// Parse `run_id` or `run_id/attempt` into its numeric parts.
fn parse_run_spec(spec: &str) -> Result<CiLogsTarget, String> {
    let message = "Supply workflow_run_id as run_id or run_id/attempt with numeric values.";
    let Some((run_id, attempt)) = split_run_spec(spec) else {
        return Err(message.into());
    };
    let Ok(run_id) = run_id.parse::<i64>() else {
        return Err(message.into());
    };
    if run_id <= 0 {
        return Err(message.into());
    }
    Ok(CiLogsTarget::Run { run_id, attempt })
}

fn split_run_spec(spec: &str) -> Option<(&str, Option<u32>)> {
    let (run_id, attempt) = match spec.split_once('/') {
        Some((run_id, attempt)) => (run_id, attempt.parse::<u32>().ok()),
        None => (spec, None),
    };
    if spec.contains('/') && attempt.is_none() {
        return None;
    }
    Some((run_id, attempt))
}

/// Options tuned by the run/job inputs; defaults mirror the shared
/// extraction constants.
pub(crate) struct LogsOptions {
    patterns: Option<Vec<String>>,
    line_cap: usize,
    context_lines: usize,
    head_lines: usize,
}

impl LogsOptions {
    fn from_input(input: &CiLogsInput) -> Self {
        Self {
            patterns: input.error_patterns.clone(),
            line_cap: input
                .log_line_limit
                .map_or(LOG_LINE_LIMIT, |limit| limit as usize),
            context_lines: input
                .error_context_lines
                .map_or(DEFAULT_CONTEXT_LINES, |lines| lines as usize),
            head_lines: input
                .head_lines
                .map_or(DEFAULT_HEAD_LINES, |lines| lines as usize),
        }
    }
}

pub async fn ci_logs(input: CiLogsInput) -> Result<Value, String> {
    ci_logs_with_gh(input, Path::new("gh")).await
}

pub async fn ci_logs_with_gh(input: CiLogsInput, gh_bin: &Path) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let target = input.target().expect("target validated");
    match target {
        CiLogsTarget::Run { run_id, attempt } => {
            run_digest(&input, gh_bin, &host, &login, run_id, attempt).await
        }
        CiLogsTarget::Job(job_id) => job_evidence(&input, gh_bin, &host, &login, job_id).await,
    }
}

/// Run digest: resolve the run, list its jobs across pages and extract
/// evidence for the failed jobs (or every job when requested).
async fn run_digest(
    input: &CiLogsInput,
    gh_bin: &Path,
    host: &str,
    login: &str,
    run_id: i64,
    attempt: Option<u32>,
) -> Result<Value, String> {
    let run = fetch_workflow_run(gh_bin, host, &input.owner, &input.repo, run_id).await?;
    let recorded_attempt = run["run_attempt"].as_u64().map(|a| a as u32);
    resolve_run_attempt(recorded_attempt, attempt)?;
    let listing = list_run_jobs(gh_bin, host, &input.owner, &input.repo, run_id, attempt).await?;
    let fetched_jobs = listing["jobs"].as_array().map_or(0, Vec::len);
    let (selected, failing_count) = select_digest_jobs(
        listing["jobs"].as_array().cloned().unwrap_or_default(),
        input.include_successful_jobs.unwrap_or(false),
    );
    let options = LogsOptions::from_input(input);
    let entries =
        download_job_logs(gh_bin, host, &input.owner, &input.repo, &selected, &options).await;
    Ok(run_reply(&RunDigest {
        host,
        login,
        run: &run,
        requested_attempt: resolve_digest_attempt(recorded_attempt, attempt),
        listing: &listing,
        fetched_jobs,
        entries,
        failing_count,
        selected_count: selected.len(),
    }))
}

/// Already-fetched pieces of a run digest reply.
struct RunDigest<'a> {
    host: &'a str,
    login: &'a str,
    run: &'a Value,
    requested_attempt: Option<u32>,
    listing: &'a Value,
    fetched_jobs: usize,
    entries: Vec<Value>,
    failing_count: usize,
    selected_count: usize,
}

/// Build the run digest reply from the fetched pieces.
fn run_reply(digest: &RunDigest<'_>) -> Value {
    let unavailable = count_unavailable(&digest.entries);
    let mut reply = json!({
        "accessPath": "workflowRun",
        "host": digest.host,
        "viewer": digest.login,
        "run": run_view(digest.run, digest.requested_attempt),
        "jobs": digest.entries,
        "counts": {
            "totalJobsRecorded": digest.listing["total_count"],
            "jobsFetched": digest.fetched_jobs,
            "jobsHaveMore": digest.listing["jobsHaveMore"],
            "failingJobs": digest.failing_count,
            "jobsSelected": digest.selected_count,
            "evidencedJobs": digest.entries.len(),
            "logsUnavailable": unavailable,
        },
    });
    if digest.selected_count == 0 {
        reply["message"] = json!(if run_completed(digest.run) {
            "No failed jobs found in the workflow run."
        } else {
            "The workflow run has not completed yet; no conclusions to report."
        });
    }
    reply
}

/// Whether the run record reports a completed status (REST spells it in
/// lower case).
fn run_completed(run: &Value) -> bool {
    run["status"]
        .as_str()
        .is_some_and(|status| status.eq_ignore_ascii_case("completed"))
}

fn count_unavailable(entries: &[Value]) -> usize {
    entries
        .iter()
        .filter(|entry| entry["logAvailability"] == "unavailable")
        .count()
}

/// Build the compact run metadata of the digest reply.
fn run_view(run: &Value, requested_attempt: Option<u32>) -> Value {
    let mut view = json!({
        "id": run["id"],
        "name": run["name"],
        "event": run["event"],
        "headBranch": run["head_branch"],
        "headSha": run["head_sha"],
        "status": run["status"],
        "conclusion": run["conclusion"],
        "runAttempt": requested_attempt.map_or_else(
            || run["run_attempt"].clone(),
            |attempt| json!(attempt),
        ),
        "htmlUrl": run["html_url"],
    });
    if let Some(attempt) = requested_attempt
        && view["runAttempt"].as_u64() != run["run_attempt"].as_u64()
    {
        view["requestedAttempt"] = json!(attempt);
    }
    view
}

/// Single job evidence: read the job record and download its log,
/// optionally resolving the same job name under a different run attempt.
async fn job_evidence(
    input: &CiLogsInput,
    gh_bin: &Path,
    host: &str,
    login: &str,
    job_id: i64,
) -> Result<Value, String> {
    let job = fetch_action_job(gh_bin, host, &input.owner, &input.repo, job_id).await?;
    let own_attempt = job["run_attempt"].as_u64().map(|attempt| attempt as u32);
    let (log_job_id, log_attempt, resolved) = resolve_log_job(
        gh_bin,
        host,
        &input.owner,
        &input.repo,
        &job,
        job_id,
        input.run_attempt,
    )
    .await?;
    let options = job_options(input);
    let mut entry = job_log_entry_with(
        gh_bin,
        host,
        &input.owner,
        &input.repo,
        &job,
        log_job_id,
        &options,
    )
    .await;
    entry["conclusion"] = job["conclusion"].clone();
    entry["logExpiresAt"] = job["logExpiresAt"].clone();
    if requested_other_attempt(input.run_attempt, own_attempt) {
        entry["runAttempt"] = json!(log_attempt);
        if resolved {
            entry["resolvedFromAttempt"] = json!(true);
        }
    }
    Ok(json!({
        "accessPath": "singleJob",
        "host": host,
        "viewer": login,
        "job": job_view(&job, log_attempt),
        "log": entry,
    }))
}

fn job_options(input: &CiLogsInput) -> EvidenceOptions {
    let options = LogsOptions::from_input(input);
    EvidenceOptions {
        patterns: options.patterns,
        line_cap: options.line_cap,
        context_lines: options.context_lines,
        head_lines: options.head_lines,
    }
}

/// True when the caller asked for another attempt than the job's own.
fn requested_other_attempt(requested: Option<u32>, own: Option<u32>) -> bool {
    requested.is_some_and(|attempt| own != Some(attempt))
}

/// Choose which job supplies the log: the record's own job by default, or
/// the same-named job of the requested run attempt otherwise.
async fn resolve_log_job(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    job: &Value,
    job_id: i64,
    requested: Option<u32>,
) -> Result<(i64, Option<u32>, bool), String> {
    let own_attempt = job["run_attempt"].as_u64().map(|attempt| attempt as u32);
    let Some(requested) = requested else {
        return Ok((job_id, own_attempt, false));
    };
    if own_attempt == Some(requested) {
        return Ok((job_id, own_attempt, false));
    }
    let run_id = job["run_id"].as_i64().ok_or_else(|| {
        "Cannot resolve run_attempt: the job record has no workflow run id.".to_owned()
    })?;
    job_id_for_attempt(gh_bin, host, owner, repo, run_id, job, requested)
        .await?
        .map_or_else(
            || Ok((job_id, own_attempt, false)),
            |resolved| Ok((resolved, Some(requested), true)),
        )
}

/// Find the same-named job of a specific run attempt via
/// `GET .../runs/{id}/attempts/{attempt}/jobs`.
async fn job_id_for_attempt(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    run_id: i64,
    job: &Value,
    attempt: u32,
) -> Result<Option<i64>, String> {
    let name = job["name"].as_str().unwrap_or_default();
    let args = [
        "api".to_owned(),
        "--hostname".to_owned(),
        host.to_owned(),
        format!("repos/{owner}/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100"),
    ];
    let listing: Value = run_gh(gh_bin, &args, "listing the requested run attempt jobs").await?;
    Ok(listing["jobs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|candidate| candidate["name"].as_str() == Some(name))
        .and_then(|candidate| candidate["id"].as_i64()))
}

/// REST `GET /repos/{o}/{r}/actions/runs/{id}` (latest attempt).
async fn fetch_workflow_run(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    run_id: i64,
) -> Result<Value, String> {
    let args = [
        "api".to_owned(),
        "--hostname".to_owned(),
        host.to_owned(),
        format!("repos/{owner}/{repo}/actions/runs/{run_id}"),
    ];
    let run: Value = run_gh(gh_bin, &args, "reading the workflow run").await?;
    if run["id"].as_i64().is_none() {
        return Err(format!(
            "Workflow run {run_id} not found in {owner}/{repo}."
        ));
    }
    Ok(run)
}

/// The attempt the digest covers: the requested one or the run record's
/// own latest attempt.
fn resolve_digest_attempt(recorded: Option<u32>, requested: Option<u32>) -> Option<u32> {
    requested.or(recorded)
}

/// Reject a requested attempt beyond the run record's latest attempt; an
/// earlier attempt's jobs are read from the attempt's own jobs endpoint.
fn resolve_run_attempt(recorded: Option<u32>, requested: Option<u32>) -> Result<(), String> {
    let latest = recorded.unwrap_or_default();
    if requested.is_some_and(|attempt| attempt > latest) {
        return Err(format!(
            "Run attempt {} was requested but the run record reports attempt {latest}.",
            requested.map_or_else(String::new, |value| value.to_string())
        ));
    }
    Ok(())
}

/// REST `GET /repos/{o}/{r}/actions/jobs/{id}`.
async fn fetch_action_job(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    job_id: i64,
) -> Result<Value, String> {
    let args = [
        "api".to_owned(),
        "--hostname".to_owned(),
        host.to_owned(),
        format!("repos/{owner}/{repo}/actions/jobs/{job_id}"),
    ];
    let job: Value = run_gh(gh_bin, &args, "reading the workflow job").await?;
    if job["id"].as_i64().is_none() {
        return Err(format!(
            "Workflow job {job_id} not found in {owner}/{repo}."
        ));
    }
    Ok(job)
}

/// Compact job metadata of the single job reply.
fn job_view(job: &Value, run_attempt: Option<u32>) -> Value {
    json!({
        "jobId": job["id"],
        "jobName": job["name"],
        "runId": job["run_id"],
        "runAttempt": run_attempt.map_or_else(
            || job["run_attempt"].clone(),
            |attempt| json!(attempt),
        ),
        "status": job["status"],
        "conclusion": job["conclusion"],
        "startedAt": job["started_at"],
        "completedAt": job["completed_at"],
        "htmlUrl": job["html_url"],
    })
}

/// Page through the run's jobs — `/runs/{id}/jobs` for the latest attempt
/// or `/runs/{id}/attempts/{n}/jobs` for a requested one — up to
/// `JOB_PAGE_LIMIT` pages of `PAGE_SIZE`; `jobsHaveMore` reports when the
/// run recorded more jobs than were fetched.
async fn list_run_jobs(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    run_id: i64,
    attempt: Option<u32>,
) -> Result<Value, String> {
    let base = attempt.map_or_else(
        || format!("runs/{run_id}/jobs"),
        |attempt| format!("runs/{run_id}/attempts/{attempt}/jobs"),
    );
    let mut jobs: Vec<Value> = Vec::new();
    let mut total_count = 0i64;
    for page in 1..=JOB_PAGE_LIMIT {
        let args = [
            "api".to_owned(),
            "--hostname".to_owned(),
            host.to_owned(),
            format!("repos/{owner}/{repo}/actions/{base}?page={page}&per_page={PAGE_SIZE}"),
        ];
        let listing: Value = run_gh(gh_bin, &args, "listing the workflow run jobs").await?;
        total_count = listing["total_count"].as_i64().unwrap_or(0);
        let fetched = listing["jobs"].as_array().cloned().unwrap_or_default();
        let fetched_count = fetched.len();
        jobs.extend(fetched);
        if fetched_count < PAGE_SIZE || jobs.len() as i64 >= total_count {
            break;
        }
    }
    Ok(json!({
        "jobs": jobs,
        "total_count": total_count,
        "jobsHaveMore": total_count as usize > jobs.len(),
        "pagesFetched": jobs.len().div_ceil(PAGE_SIZE).max(if jobs.is_empty() { 0 } else { 1 }),
    }))
}

/// Choose the digest jobs: every failed job, plus every other job when
/// successful jobs were requested. Groups same-named jobs across the pages
/// so failed attempts stay adjacent, newest first.
fn select_digest_jobs(jobs: Vec<Value>, include_successful: bool) -> (Vec<Value>, usize) {
    let grouped = group_jobs(jobs);
    let mut selected = Vec::new();
    let mut failing_count = 0usize;
    for attempts in grouped.into_values() {
        if latest_is_failing(&attempts) {
            failing_count += 1;
            selected.extend(recent_attempts(attempts, MAX_ATTEMPTS));
        } else if include_successful {
            selected.extend(recent_attempts(attempts, 1));
        }
    }
    (selected, failing_count)
}

/// Group REST jobs by name (a REST listing has a single workflow source, so
/// the job name is the grouping key).
fn group_jobs(jobs: Vec<Value>) -> std::collections::BTreeMap<String, Vec<Value>> {
    let mut grouped = std::collections::BTreeMap::<String, Vec<Value>>::new();
    for job in jobs {
        grouped
            .entry(job["name"].as_str().unwrap_or_default().to_owned())
            .or_default()
            .push(job);
    }
    grouped
}

/// Whether the newest attempt of a job ended in a failing conclusion.
fn latest_is_failing(attempts: &[Value]) -> bool {
    let latest = newest_first(attempts).first().cloned().unwrap_or_default();
    is_failing_conclusion(latest["conclusion"].as_str().unwrap_or_default())
}

/// Sort attempts newest first, mirroring the pull request path's order.
fn newest_first(attempts: &[Value]) -> Vec<Value> {
    let mut sorted: Vec<Value> = attempts.to_vec();
    sorted.sort_unstable_by(|a, b| rank_job(b).cmp(&rank_job(a)));
    sorted
}

/// Newest-first sort key: run attempt, then start time, then job id.
fn rank_job(job: &Value) -> (u64, &str, Option<i64>) {
    (
        job["run_attempt"].as_u64().unwrap_or(0),
        job["started_at"].as_str().unwrap_or_default(),
        job["id"].as_i64(),
    )
}

/// Keep the newest `limit` attempts of one job.
fn recent_attempts(mut attempts: Vec<Value>, limit: u32) -> Vec<Value> {
    attempts = newest_first(&attempts);
    attempts.truncate(limit as usize);
    attempts
}

fn is_failing_conclusion(conclusion: &str) -> bool {
    let conclusion = conclusion.to_ascii_uppercase();
    crate::ci::FAILING_CONCLUSIONS.contains(&conclusion.as_str())
}

/// Download each selected job's log and extract its evidence.
async fn download_job_logs(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    jobs: &[Value],
    options: &LogsOptions,
) -> Vec<Value> {
    let mut logs = Vec::new();
    for job in jobs {
        let Some(job_id) = job["id"].as_i64() else {
            continue;
        };
        let mut entry = job_log_entry_with(
            gh_bin,
            host,
            owner,
            repo,
            &rest_log_job(job),
            job_id,
            &convert_options(options),
        )
        .await;
        entry["conclusion"] = job["conclusion"].clone();
        if let Some(expires) = job.get("logExpiresAt") {
            entry["logExpiresAt"] = expires.clone();
        }
        logs.push(entry);
    }
    logs
}

/// Map a REST job record's snake_case fields onto the camelCase keys the
/// shared log entry projection reads (`name`, `logExpiresAt` already
/// align; `run_attempt` needs the rename).
fn rest_log_job(job: &Value) -> Value {
    let mut mapped = job.clone();
    if let Some(attempt) = mapped
        .as_object_mut()
        .and_then(|map| map.remove("run_attempt"))
    {
        mapped["runAttempt"] = attempt;
    }
    mapped
}

fn convert_options(options: &LogsOptions) -> EvidenceOptions {
    EvidenceOptions {
        patterns: options.patterns.clone(),
        line_cap: options.line_cap,
        context_lines: options.context_lines,
        head_lines: options.head_lines,
    }
}
