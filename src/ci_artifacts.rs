use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

use crate::gh::{
    active_login, command_failure, is_valid_full_sha, normalize_host, run_gh, validate_repo_target,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiArtifactsInput {
    pub owner: String,
    pub repo: String,
    pub host: Option<String>,
    pub workflow_run_id: Option<u64>,
    /// Select the latest matching workflow run by workflow ID or filename on page one.
    pub workflow: Option<String>,
    pub name: Option<String>,
    /// Filter the returned page by workflow head branch.
    pub branch: Option<String>,
    /// Filter the returned page by full workflow head SHA.
    pub head_sha: Option<String>,
    /// Page size from 1 to 100. Defaults to 30.
    pub limit: Option<u32>,
    pub page: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CiArtifactDownloadInput {
    pub owner: String,
    pub repo: String,
    pub host: Option<String>,
    pub artifact_id: u64,
    /// Absolute path for a new ZIP file in an existing directory.
    pub dest: String,
}

pub async fn ci_artifacts(mut input: CiArtifactsInput, gh: &Path) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    validate_repo_target(&input.owner, &input.repo, &host)?;
    let limit = input.limit.unwrap_or(30);
    let page = input.page.unwrap_or(1);
    validate_listing(&input, page, limit)?;
    let viewer = active_login(gh, &host).await?;
    if input.workflow.is_some() {
        input.workflow_run_id = Some(latest_run(&input, gh, &host).await?);
    }
    let args = listing_args(&input, &host, page, limit)?;
    let listing: Value = run_gh(gh, &args, "listing artifacts").await?;
    let total = listing["total_count"]
        .as_u64()
        .ok_or("Missing artifact count.")?;
    let records = listing["artifacts"]
        .as_array()
        .ok_or("Missing artifacts.")?;
    let artifacts: Vec<_> = records
        .iter()
        .filter(|item| matches_filters(item, &input))
        .map(|item| artifact_view(item, input.workflow_run_id))
        .collect();
    let more = u64::from(page) * u64::from(limit) < total;
    Ok(json!({
        "host":host,"viewer":viewer,"runId":input.workflow_run_id,
        "artifacts":artifacts,"totalArtifactsRecorded":total,
        "artifactsFetched":records.len(),"artifactsReturned":artifacts.len(),
        "hasMore":more,"nextPage":if more {page.checked_add(1)} else {None}
    }))
}

async fn latest_run(input: &CiArtifactsInput, gh: &Path, host: &str) -> Result<u64, String> {
    let path = crate::ci_runs::workflow_path(input.workflow.as_deref())?;
    let mut args = vec![
        "api".into(),
        "--hostname".into(),
        host.into(),
        "--method".into(),
        "GET".into(),
        format!("repos/{}/{}/actions/{path}runs", input.owner, input.repo),
        "-f".into(),
        "per_page=1".into(),
    ];
    for (key, value) in [("branch", &input.branch), ("head_sha", &input.head_sha)] {
        if let Some(value) = value {
            args.extend(["-f".into(), format!("{key}={value}")]);
        }
    }
    let reply: Value = run_gh(gh, &args, "selecting the latest workflow run").await?;
    reply["workflow_runs"][0]["id"]
        .as_u64()
        .ok_or_else(|| "No matching workflow run found.".into())
}

fn validate_listing(input: &CiArtifactsInput, page: u32, limit: u32) -> Result<(), String> {
    if input.workflow.is_some() && (input.workflow_run_id.is_some() || page != 1) {
        return Err(
            "Use workflow only on page one. Continue with the returned runId as workflow_run_id."
                .into(),
        );
    }
    if page == 0 || !(1..=100).contains(&limit) {
        return Err("Supply a positive page and a limit between 1 and 100.".into());
    }
    if input
        .head_sha
        .as_deref()
        .is_some_and(|sha| !is_valid_full_sha(sha))
    {
        return Err("Supply a full 40-character hexadecimal commit SHA.".into());
    }
    Ok(())
}

fn listing_args(
    input: &CiArtifactsInput,
    host: &str,
    page: u32,
    limit: u32,
) -> Result<Vec<String>, String> {
    let scope = match input.workflow_run_id {
        Some(0) => return Err("Supply a positive workflow_run_id.".into()),
        Some(id) => format!("runs/{id}/"),
        None => String::new(),
    };
    let mut args = vec![
        "api".into(),
        "--hostname".into(),
        host.into(),
        "--method".into(),
        "GET".into(),
        format!(
            "repos/{}/{}/actions/{scope}artifacts",
            input.owner, input.repo
        ),
        "-f".into(),
        format!("per_page={limit}"),
        "-f".into(),
        format!("page={page}"),
    ];
    if let Some(name) = &input.name {
        args.extend(["-f".into(), format!("name={name}")]);
    }
    Ok(args)
}

fn matches_filters(item: &Value, input: &CiArtifactsInput) -> bool {
    let run = &item["workflow_run"];
    input
        .branch
        .as_deref()
        .is_none_or(|branch| run["head_branch"] == branch)
        && input
            .head_sha
            .as_deref()
            .is_none_or(|sha| run["head_sha"] == sha.to_ascii_lowercase())
}

fn artifact_view(item: &Value, run_id: Option<u64>) -> Value {
    let run = &item["workflow_run"];
    json!({"id":item["id"],"name":item["name"],"sizeInBytes":item["size_in_bytes"],
        "expired":item["expired"],"expiresAt":item["expires_at"],"digest":item["digest"],
        "runId":run["id"].as_u64().or(run_id),"headSha":run["head_sha"],"branch":run["head_branch"]})
}

struct PartialZip(PathBuf);

impl Drop for PartialZip {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub async fn ci_artifact_download(
    input: CiArtifactDownloadInput,
    gh: &Path,
) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    validate_repo_target(&input.owner, &input.repo, &host)?;
    let dest = Path::new(&input.dest);
    if input.artifact_id == 0
        || !dest.is_absolute()
        || dest.extension().is_none_or(|ext| ext != "zip")
    {
        return Err("Supply a positive artifact_id and an absolute .zip destination.".into());
    }
    let viewer = active_login(gh, &host).await?;
    let endpoint = format!(
        "repos/{}/{}/actions/artifacts/{}",
        input.owner, input.repo, input.artifact_id
    );
    let metadata: Value = run_gh(
        gh,
        &["api", "--hostname", &host, &endpoint],
        "reading artifact metadata",
    )
    .await?;
    let size = artifact_size(&metadata, input.artifact_id)?;
    let path = dest.with_extension("zip.part");
    let file = fs::File::create_new(&path).map_err(
        |_| "Cannot create temporary ZIP. Check directory access and concurrent downloads.",
    )?;
    let partial = PartialZip(path);
    download_zip(gh, &host, &endpoint, file).await?;
    verify_zip(&partial.0, size)?;
    fs::hard_link(&partial.0, dest).map_err(
        |_| "Cannot publish ZIP. Use a new destination on a filesystem supporting hard links.",
    )?;
    Ok(
        json!({"viewer":viewer,"host":host,"artifactId":input.artifact_id,"dest":dest,"sizeInBytes":size}),
    )
}

fn artifact_size(metadata: &Value, id: u64) -> Result<u64, String> {
    if metadata["id"] != id || metadata["expired"] != false {
        return Err("Artifact is expired or does not match the requested ID.".into());
    }
    metadata["size_in_bytes"]
        .as_u64()
        .ok_or_else(|| "Missing artifact size.".into())
}

async fn download_zip(gh: &Path, host: &str, endpoint: &str, file: fs::File) -> Result<(), String> {
    let mut command = Command::new(gh);
    command
        .args(["api", "--hostname", host, &format!("{endpoint}/zip")])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(file))
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().map_err(|_| "Cannot start GitHub CLI.")?;
    let output = timeout(Duration::from_secs(120), child.wait_with_output())
        .await
        .map_err(|_| "Artifact download timed out.")?
        .map_err(|_| "Cannot run GitHub CLI.")?;
    if !output.status.success() {
        return Err(command_failure(&output, "downloading artifact"));
    }
    Ok(())
}

fn verify_zip(path: &Path, size: u64) -> Result<(), String> {
    let mut file = fs::File::open(path).map_err(|_| "Cannot open downloaded artifact.")?;
    let mut signature = [0; 4];
    file.read_exact(&mut signature)
        .map_err(|_| "Incomplete ZIP header.")?;
    if file.metadata().map_err(|_| "Cannot read ZIP size.")?.len() != size
        || !matches!(&signature, b"PK\x03\x04" | b"PK\x05\x06")
    {
        return Err("Artifact size or ZIP signature mismatch.".into());
    }
    Ok(())
}
