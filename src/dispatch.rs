use std::{collections::BTreeMap, path::Path};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::gh::{
    active_login, compare_commits, normalize_actor_login, normalize_host, run_gh,
    validate_optional_cursor, validate_repo_target, verify_graphql_viewer,
};

const QUERY: &str = include_str!("dispatch.graphql");

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DispatchScanInput {
    pub owner: String,
    pub repo: String,
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
    /// Continue open pullRequests from the previous page's endCursor.
    pub cursor: Option<String>,
    /// Include draft pull requests. Defaults to false.
    pub include_drafts: Option<bool>,
}

impl DispatchScanInput {
    pub fn validate(&self, host: &str) -> Result<(), String> {
        validate_repo_target(&self.owner, &self.repo, host)?;
        validate_optional_cursor(self.cursor.as_deref())
    }
}

pub async fn dispatch_scan(input: DispatchScanInput) -> Result<Value, String> {
    dispatch_scan_with_gh(input, Path::new("gh")).await
}

pub async fn dispatch_scan_with_gh(
    input: DispatchScanInput,
    gh_bin: &Path,
) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let args = build_scan_args(&input, &host, &login);

    let response: Value = run_gh(gh_bin, &args, "scanning open pull requests").await?;
    let data = verify_graphql_viewer(&response, &login, "scanning open pull requests")?;
    let connection = data["repository"]["pullRequests"]
        .as_object()
        .cloned()
        .ok_or("Repository pull requests are unavailable to the active gh account.")?;

    let include_drafts = input.include_drafts.unwrap_or(false);
    let page_info = connection.get("pageInfo").cloned().unwrap_or(Value::Null);
    let raw_nodes = connection["nodes"].as_array().cloned().unwrap_or_default();

    let (candidates, summary) = project_candidates(
        gh_bin,
        &host,
        &input.owner,
        &input.repo,
        raw_nodes,
        include_drafts,
    )
    .await;

    Ok(json!({
        "host": host,
        "viewer": login,
        "summary": summary,
        "pullRequests": {
            "nodes": candidates,
            "pageInfo": page_info,
        }
    }))
}

fn build_scan_args(input: &DispatchScanInput, host: &str, login: &str) -> Vec<String> {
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
        "-f".into(),
        format!("login={login}"),
    ];
    if let Some(cursor) = &input.cursor {
        args.extend(["-f".into(), format!("cursor={cursor}")]);
    }
    args
}

async fn project_candidates(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    nodes: Vec<Value>,
    include_drafts: bool,
) -> (Vec<Value>, Value) {
    let mut counts = BTreeMap::from([("draftSkipped", 0usize), ("bump", 0usize), ("code", 0usize)]);
    let mut retained = Vec::new();
    for mut node in nodes {
        if node["isDraft"] == true && !include_drafts {
            *counts.entry("draftSkipped").or_default() += 1;
            continue;
        }
        if let Some(pr) = shape_candidate(&mut node) {
            let kind = if pr["kind"] == "bump" { "bump" } else { "code" };
            *counts.entry(kind).or_default() += 1;
            retained.push(Value::Object(pr));
        }
    }
    attach_comparisons(gh_bin, host, owner, repo, &mut retained).await;
    (retained, json!(counts))
}

fn shape_candidate(node: &mut Value) -> Option<Map<String, Value>> {
    normalize_actor_login(&mut node["author"]);
    let mut pr = node.as_object()?.clone();
    let is_bump = pr["author"]["login"] == "dependabot[bot]";
    pr.insert("kind".into(), json!(if is_bump { "bump" } else { "code" }));

    let base_sha = pr.remove("baseRef").unwrap_or(Value::Null)["target"]["oid"].clone();
    pr.insert("_baseTargetOid".into(), base_sha);

    let head = pr.remove("head").unwrap_or(Value::Null);
    let commit = &head["nodes"][0]["commit"];
    let checks_state = if commit["oid"] == pr["headRefOid"] {
        commit["statusCheckRollup"]["state"].clone()
    } else {
        Value::Null
    };
    pr.insert("checksState".into(), checks_state);

    let review = pr.remove("viewerReview").unwrap_or(Value::Null)["nodes"][0].clone();
    let approved_current =
        review["state"] == "APPROVED" && review["commit"]["oid"] == pr["headRefOid"];
    pr.insert("viewerApprovedCurrentHead".into(), json!(approved_current));
    pr.insert("viewerReview".into(), review);
    let reactions = active_reactions(&mut pr);
    pr.insert("activeViewerReactions".into(), reactions);
    Some(pr)
}

fn active_reactions(pr: &mut Map<String, Value>) -> Value {
    let groups = pr.remove("viewerReactions").unwrap_or(Value::Null);
    let list: Vec<String> = groups
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| g["viewerHasReacted"] == true)
        .filter_map(|g| g["content"].as_str().map(str::to_owned))
        .collect();
    json!(list)
}

async fn attach_comparisons(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    candidates: &mut [Value],
) {
    let futures: Vec<_> = candidates
        .iter()
        .map(|pr| {
            let base = pr["_baseTargetOid"].clone();
            let head = pr["headRefOid"].clone();
            let gh = gh_bin.to_path_buf();
            let host = host.to_owned();
            let owner = owner.to_owned();
            let repo = repo.to_owned();
            async move { compare_commits(&gh, &host, &owner, &repo, &base, &head).await }
        })
        .collect();

    let results = futures_join_all(futures).await;
    for (pr, comparison) in candidates.iter_mut().zip(results) {
        if let Some(map) = pr.as_object_mut() {
            map.remove("_baseTargetOid");
            map.insert("branchComparison".into(), comparison);
        }
    }
}

async fn futures_join_all<F: std::future::Future<Output = Value> + Send + 'static>(
    futures: Vec<F>,
) -> Vec<Value> {
    let mut handles = Vec::with_capacity(futures.len());
    for fut in futures {
        handles.push(tokio::spawn(fut));
    }
    let mut outputs = Vec::with_capacity(handles.len());
    for handle in handles {
        outputs.push(
            handle
                .await
                .unwrap_or_else(|_| json!({ "status": "unavailable" })),
        );
    }
    outputs
}
