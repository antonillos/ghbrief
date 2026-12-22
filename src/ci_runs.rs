use std::path::Path;

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ci_logs::{CiLogsTarget, fetch_workflow_run, list_run_jobs, parse_run_spec, run_view};
use crate::gh::{
    active_login, is_valid_full_sha, is_valid_repo_segment, normalize_host, run_gh,
    validate_repo_target,
};

const PAGE_SIZE: usize = 30;
const MAX_PAGE: usize = 34;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiStatusInput {
    pub owner: String,
    pub repo: String,
    /// Pull request number.
    pub number: Option<i32>,
    /// Branch, tag or commit SHA. Mutually exclusive with number.
    pub r#ref: Option<String>,
    /// Reject a snapshot whose head differs from this full commit SHA.
    pub expected_head_sha: Option<String>,
    pub host: Option<String>,
}

const STATUS_FIELDS: &str = r#"
fragment Progress on StatusCheckRollup {
  commit { oid }
  state
  contexts(first: 100) {
    pageInfo { hasNextPage }
    nodes {
      __typename
      ... on CheckRun { name status conclusion checkSuite { app { id } commit { oid } workflowRun { runNumber event workflow { id } } } }
      ... on StatusContext { state }
    }
    totalCount
    checkRunCountsByState { state count }
    statusContextCountsByState { state count }
  }
}
"#;

const PR_STATUS_QUERY: &str = r#"
query($owner: String!, $repo: String!, $number: Int!) {
  viewer { login }
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      headRefOid mergeable mergeStateStatus
      statusCheckRollup { ...Progress }
    }
  }
}
"#;

const REF_STATUS_QUERY: &str = r#"
query($owner: String!, $repo: String!, $ref: String!) {
  viewer { login }
  repository(owner: $owner, name: $repo) {
    object(expression: $ref) {
      ... on Commit { ...Snapshot }
      ... on Tag { target { ... on Commit { ...Snapshot } } }
    }
  }
}
fragment Snapshot on Commit {
  headRefOid: oid
  statusCheckRollup { ...Progress }
}
"#;

pub async fn ci_status(input: CiStatusInput) -> Result<Value, String> {
    ci_status_with_gh(input, Path::new("gh")).await
}

pub async fn ci_status_with_gh(input: CiStatusInput, gh_bin: &Path) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    validate_repo_target(&input.owner, &input.repo, &host)?;
    let args = status_args(&input, &host)?;
    let expected = input
        .expected_head_sha
        .as_deref()
        .map(full_sha)
        .transpose()?;
    let viewer = active_login(gh_bin, &host).await?;
    let response: Value = run_gh(gh_bin, &args, "reading PR CI status").await?;
    let data = crate::gh::verify_graphql_viewer(&response, &viewer, "reading PR CI status")?;
    let repository = &data["repository"];
    let pr = match input.number {
        Some(_) => &repository["pullRequest"],
        None => repository["object"]
            .get("target")
            .unwrap_or(&repository["object"]),
    };
    let sha = full_sha(
        pr["headRefOid"]
            .as_str()
            .ok_or("Missing commit SHA for the requested PR or ref.")?,
    )?;
    if expected.is_some_and(|expected| sha != expected) {
        return Err("Commit SHA did not match expected_head_sha.".into());
    }
    Ok(json!({
        "host": host, "viewer": viewer, "number": input.number, "headSha": sha,
        "mergeable": pr["mergeable"], "mergeStateStatus": pr["mergeStateStatus"],
        "isMergeable": crate::review::mergeable_flag(&pr["mergeable"]),
        "checks": check_progress(&pr["statusCheckRollup"], &sha)?,
    }))
}

fn status_args(input: &CiStatusInput, host: &str) -> Result<Vec<String>, String> {
    let (query, flag, selector) = match (input.number, input.r#ref.as_deref()) {
        (Some(number), None) if number > 0 => (PR_STATUS_QUERY, "-F", format!("number={number}")),
        (None, Some(reference)) if !reference.trim().is_empty() => {
            (REF_STATUS_QUERY, "-f", format!("ref={reference}"))
        }
        _ => return Err("Supply either a positive PR number or a non-empty ref.".into()),
    };
    Ok(vec![
        "api".into(),
        "--hostname".into(),
        host.into(),
        "graphql".into(),
        "-f".into(),
        format!("query={query}{STATUS_FIELDS}"),
        "-f".into(),
        format!("owner={}", input.owner),
        "-f".into(),
        format!("repo={}", input.repo),
        flag.into(),
        selector,
    ])
}

fn check_progress(rollup: &Value, sha: &str) -> Result<Value, String> {
    if rollup.is_null() {
        return Ok(
            json!({"state": "noChecks", "effectiveState": "noChecks", "supersededCancellations": 0, "rollupState": null, "completed": 0, "total": 0}),
        );
    }
    if rollup["commit"]["oid"] != sha {
        return Err("Status rollup does not belong to the pull request head.".into());
    }
    let contexts = &rollup["contexts"];
    let total = contexts["totalCount"]
        .as_u64()
        .ok_or("Missing status context count.")?;
    let completed = completed_contexts(&contexts["checkRunCountsByState"])
        + completed_contexts(&contexts["statusContextCountsByState"]);
    if completed > total {
        return Err("Completed status context count exceeds the total.".into());
    }
    let state = match (total, completed, rollup["state"].as_str()) {
        (0, _, _) => "noChecks",
        (_, _, Some("FAILURE" | "ERROR")) => "failing",
        (total, completed, Some("SUCCESS")) if completed == total => "passing",
        _ => "pending",
    };
    let mut checks = json!({
        "state": state, "rollupState": rollup["state"], "completed": completed, "total": total,
    });
    crate::effective_checks::annotate(&mut checks, contexts, sha, state);
    Ok(checks)
}

fn completed_contexts(counts: &Value) -> u64 {
    counts
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            matches!(
                entry["state"].as_str(),
                Some(
                    "ACTION_REQUIRED"
                        | "CANCELLED"
                        | "COMPLETED"
                        | "ERROR"
                        | "FAILURE"
                        | "NEUTRAL"
                        | "SKIPPED"
                        | "STALE"
                        | "STARTUP_FAILURE"
                        | "SUCCESS"
                        | "TIMED_OUT"
                )
            )
        })
        .filter_map(|entry| entry["count"].as_u64())
        .sum()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiRunsInput {
    pub owner: String,
    pub repo: String,
    /// Full 40-character commit SHA.
    pub head_sha: Option<String>,
    /// Triggering event, such as pull_request. Combines with SHA, branch and workflow filters.
    pub event: Option<String>,
    pub branch: Option<String>,
    /// Workflow ID or file name, such as ci.yml.
    pub workflow: Option<String>,
    pub host: Option<String>,
    /// Continue with nextPage from the preceding response.
    pub page: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiRunStatusInput {
    pub owner: String,
    pub repo: String,
    /// Workflow run ID or run_id/attempt.
    pub workflow_run_id: String,
    pub expected_head_sha: Option<String>,
    pub host: Option<String>,
}

pub async fn ci_runs(input: CiRunsInput) -> Result<Value, String> {
    ci_runs_with_gh(input, Path::new("gh")).await
}

pub async fn ci_runs_with_gh(input: CiRunsInput, gh_bin: &Path) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    validate_repo_target(&input.owner, &input.repo, &host)?;
    let sha = input.head_sha.as_deref().map(full_sha).transpose()?;
    if sha.is_none()
        && input
            .branch
            .as_deref()
            .is_none_or(|branch| branch.trim().is_empty())
    {
        return Err("Supply head_sha or branch.".into());
    }
    let page = input.page.unwrap_or(1);
    let args = discovery_args(&input, &host, sha.as_deref(), page)?;
    let viewer = active_login(gh_bin, &host).await?;
    let listing = run_gh(gh_bin, &args, "listing workflow runs").await?;
    discovery_reply(&input, &listing, &host, &viewer, sha.as_deref(), page)
}

fn full_sha(sha: &str) -> Result<String, String> {
    if !is_valid_full_sha(sha) {
        return Err("Supply a full 40-character hexadecimal commit SHA.".into());
    }
    Ok(sha.to_ascii_lowercase())
}

fn discovery_args(
    input: &CiRunsInput,
    host: &str,
    sha: Option<&str>,
    page: usize,
) -> Result<Vec<String>, String> {
    if !(1..=MAX_PAGE).contains(&page) {
        return Err(format!("Supply page between 1 and {MAX_PAGE}."));
    }
    let workflow_path = workflow_path(input.workflow.as_deref())?;
    let mut args = vec![
        "api".into(),
        "--hostname".into(),
        host.into(),
        "--method".into(),
        "GET".into(),
        format!(
            "repos/{}/{}/actions/{workflow_path}runs",
            input.owner, input.repo
        ),
    ];
    if let Some(sha) = sha {
        args.extend(["-f".into(), format!("head_sha={sha}")]);
    }
    args.extend([
        "-f".into(),
        format!("per_page={PAGE_SIZE}"),
        "-f".into(),
        format!("page={page}"),
    ]);
    for (key, value) in [("event", &input.event), ("branch", &input.branch)] {
        if let Some(value) = value {
            args.extend(["-f".into(), format!("{key}={value}")]);
        }
    }
    Ok(args)
}

pub(crate) fn workflow_path(workflow: Option<&str>) -> Result<String, String> {
    let Some(workflow) = workflow else {
        return Ok(String::new());
    };
    if !is_valid_repo_segment(workflow) {
        return Err("Supply a workflow ID or a workflow file name.".into());
    }
    Ok(format!("workflows/{workflow}/"))
}

fn discovery_reply(
    input: &CiRunsInput,
    listing: &Value,
    host: &str,
    viewer: &str,
    sha: Option<&str>,
    page: usize,
) -> Result<Value, String> {
    let records = listing["workflow_runs"]
        .as_array()
        .ok_or("Missing workflow runs.")?;
    let total = listing["total_count"]
        .as_u64()
        .ok_or("Missing workflow run count.")?;
    let runs: Vec<_> = records
        .iter()
        .filter(|run| matches_run(input, run, sha))
        .map(|run| {
            let mut view = run_view(run, None);
            view["workflowId"] = run["workflow_id"].clone();
            view
        })
        .collect();
    let has_more = total > ((page - 1) * PAGE_SIZE + records.len()) as u64;
    let match_state = match (runs.len(), page == 1 && !has_more) {
        (0, true) => "noVisibleMatches",
        (1, true) => "oneMatch",
        (2.., _) => "multipleMatches",
        _ => "partial",
    };
    Ok(json!({
        "host": host, "viewer": viewer, "headSha": sha, "runs": runs,
        "matchState": match_state, "totalRunsRecorded": total,
        "runsFetched": records.len(), "runsReturned": runs.len(), "hasMore": has_more,
        "nextPage": (has_more && page < MAX_PAGE).then_some(page + 1),
    }))
}

fn matches_run(input: &CiRunsInput, run: &Value, sha: Option<&str>) -> bool {
    sha.is_none_or(|sha| run["head_sha"] == sha)
        && input
            .event
            .as_ref()
            .is_none_or(|event| run["event"] == event.as_str())
        && input
            .branch
            .as_ref()
            .is_none_or(|branch| run["head_branch"] == branch.as_str())
}

pub async fn ci_run_status(input: CiRunStatusInput) -> Result<Value, String> {
    ci_run_status_with_gh(input, Path::new("gh")).await
}

pub async fn ci_run_status_with_gh(
    input: CiRunStatusInput,
    gh_bin: &Path,
) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    validate_repo_target(&input.owner, &input.repo, &host)?;
    let expected = input
        .expected_head_sha
        .as_deref()
        .map(full_sha)
        .transpose()?;
    let CiLogsTarget::Run { run_id, attempt } = parse_run_spec(&input.workflow_run_id)? else {
        unreachable!("run spec always produces a run target");
    };
    let viewer = active_login(gh_bin, &host).await?;
    let run = fetch_workflow_run(gh_bin, &host, &input.owner, &input.repo, run_id, attempt).await?;
    let pinned = verify_run(&run, run_id, attempt, expected.as_deref())?;
    let listing = list_run_jobs(
        gh_bin,
        &host,
        &input.owner,
        &input.repo,
        run_id,
        Some(pinned),
    )
    .await?;
    status_reply(&run, &listing, &host, &viewer, pinned)
}

fn verify_run(
    run: &Value,
    id: i64,
    attempt: Option<u32>,
    expected: Option<&str>,
) -> Result<u32, String> {
    let actual = run["run_attempt"]
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or("Missing workflow run attempt.")?;
    if run["id"] != id || attempt.is_some_and(|attempt| attempt != actual) {
        return Err("Workflow run ID or attempt did not match the request.".into());
    }
    let sha = full_sha(
        run["head_sha"]
            .as_str()
            .ok_or("Missing workflow run SHA.")?,
    )?;
    if expected.is_some_and(|expected| sha != expected) {
        return Err("Workflow run SHA did not match expected_head_sha.".into());
    }
    Ok(actual)
}

fn status_reply(
    run: &Value,
    listing: &Value,
    host: &str,
    viewer: &str,
    attempt: u32,
) -> Result<Value, String> {
    let records = listing["jobs"].as_array().ok_or("Missing workflow jobs.")?;
    let jobs = records
        .iter()
        .map(|job| project_job(job, run, attempt))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "host": host, "viewer": viewer, "run": run_view(run, Some(attempt)), "jobs": jobs,
        "counts": {
            "totalJobsRecorded": listing["total_count"],
            "jobsFetched": records.len(), "jobsReturned": jobs.len(),
            "jobsHaveMore": listing["jobsHaveMore"],
        },
    }))
}

fn project_job(job: &Value, run: &Value, attempt: u32) -> Result<Value, String> {
    if job["run_id"] != run["id"]
        || job["head_sha"] != run["head_sha"]
        || (!job["run_attempt"].is_null() && job["run_attempt"] != attempt)
    {
        return Err("Workflow job does not belong to the requested run, SHA and attempt.".into());
    }
    let step = job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|step| step["status"] == "in_progress" && job["status"] == "in_progress")
        .map(|step| json!({"number": step["number"], "name": step["name"]}));
    Ok(json!({
        "jobId": job["id"], "jobName": job["name"], "status": job["status"],
        "conclusion": job["conclusion"], "activeStep": step,
    }))
}
