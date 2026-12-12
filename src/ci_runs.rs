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
pub struct CiRunsInput {
    pub owner: String,
    pub repo: String,
    /// Full 40-character commit SHA.
    pub head_sha: String,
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
    let sha = full_sha(&input.head_sha)?;
    let page = input.page.unwrap_or(1);
    let args = discovery_args(&input, &host, &sha, page)?;
    let viewer = active_login(gh_bin, &host).await?;
    let listing = run_gh(gh_bin, &args, "listing workflow runs").await?;
    discovery_reply(&input, &listing, &host, &viewer, &sha, page)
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
    sha: &str,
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
        "-f".into(),
        format!("head_sha={sha}"),
        "-f".into(),
        format!("per_page={PAGE_SIZE}"),
        "-f".into(),
        format!("page={page}"),
    ];
    for (key, value) in [("event", &input.event), ("branch", &input.branch)] {
        if let Some(value) = value {
            args.extend(["-f".into(), format!("{key}={value}")]);
        }
    }
    Ok(args)
}

fn workflow_path(workflow: Option<&str>) -> Result<String, String> {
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
    sha: &str,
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

fn matches_run(input: &CiRunsInput, run: &Value, sha: &str) -> bool {
    run["head_sha"] == sha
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
