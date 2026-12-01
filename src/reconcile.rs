use std::path::Path;

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::gh::{
    active_login, is_valid_repo_segment, normalize_host, run_gh, validate_repo_target,
    verify_graphql_viewer,
};

const INSPECT_QUERY: &str = include_str!("reconcile_inspect.graphql");
const MANAGED_STATUS_REACTIONS: [&str; 4] = ["EYES", "THUMBS_UP", "THUMBS_DOWN", "CONFUSED"];
const ADD_REACTION_MUTATION: &str = "mutation($subjectId: ID!, $content: ReactionContent!) { addReaction(input: { subjectId: $subjectId, content: $content }) { reaction { content } } }";
const REMOVE_REACTION_MUTATION: &str = "mutation($subjectId: ID!, $content: ReactionContent!) { removeReaction(input: { subjectId: $subjectId, content: $content }) { reaction { content } } }";
const MINIMIZE_MUTATION: &str = "mutation($subjectId: ID!) { minimizeComment(input: { subjectId: $subjectId, classifier: OUTDATED }) { minimizedComment { isMinimized minimizedReason } } }";
const UNMINIMIZE_MUTATION: &str = "mutation($subjectId: ID!) { unminimizeComment(input: { subjectId: $subjectId }) { unminimizedComment { isMinimized minimizedReason } } }";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReconcileInput {
    pub owner: String,
    pub repo: String,
    pub number: i32,
    /// Require the active gh account to match this GitHub login before any write.
    pub expected_login: String,
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
    /// Target status reaction on the issue or PR: "eyes", "+1" ("thumbs_up"), "-1" ("thumbs_down"), "confused", or "clear". Omit to leave reactions unchanged.
    pub status_reaction: Option<String>,
    /// GraphQL node IDs (IC_...) of viewer-owned comments on this issue/PR to minimize as OUTDATED.
    pub minimize_comment_ids: Option<Vec<String>>,
    /// GraphQL node IDs (IC_...) of viewer-owned OUTDATED comments on this issue/PR to unminimize.
    pub unminimize_comment_ids: Option<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReactionTarget {
    Set(&'static str),
    Clear,
}

impl ReconcileInput {
    pub fn validate(&self, host: &str) -> Result<(), String> {
        if self.number <= 0 {
            return Err("Supply a GitHub owner, repository and positive item number.".into());
        }
        validate_repo_target(&self.owner, &self.repo, host)?;
        if !is_valid_repo_segment(&self.expected_login) {
            return Err("Supply expected_login to guard mutations.".into());
        }
        if let Some(reaction) = &self.status_reaction {
            parse_reaction_target(reaction)?;
        }
        validate_node_id_list(self.minimize_comment_ids.as_deref())?;
        validate_node_id_list(self.unminimize_comment_ids.as_deref())?;
        ensure_disjoint_comment_sets(
            self.minimize_comment_ids.as_deref(),
            self.unminimize_comment_ids.as_deref(),
        )
    }
}

fn parse_reaction_target(raw: &str) -> Result<ReactionTarget, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "eyes" => Ok(ReactionTarget::Set("EYES")),
        "+1" | "thumbs_up" => Ok(ReactionTarget::Set("THUMBS_UP")),
        "-1" | "thumbs_down" => Ok(ReactionTarget::Set("THUMBS_DOWN")),
        "confused" => Ok(ReactionTarget::Set("CONFUSED")),
        "clear" | "none" => Ok(ReactionTarget::Clear),
        _ => Err("Unsupported status_reaction. Use eyes, +1, -1, confused, or clear.".into()),
    }
}

fn validate_node_id_list(ids: Option<&[String]>) -> Result<(), String> {
    let Some(list) = ids else {
        return Ok(());
    };
    if list.len() > 50 {
        return Err("Supply at most 50 comment node IDs per call.".into());
    }
    if list.iter().any(|id| !is_valid_node_id(id)) {
        return Err("Supply valid GitHub GraphQL comment node IDs.".into());
    }
    Ok(())
}

fn is_valid_node_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'='))
}

fn ensure_disjoint_comment_sets(
    minimize: Option<&[String]>,
    unminimize: Option<&[String]>,
) -> Result<(), String> {
    if let (Some(min_ids), Some(unmin_ids)) = (minimize, unminimize)
        && min_ids.iter().any(|id| unmin_ids.contains(id))
    {
        return Err(
            "A comment node ID cannot be minimized and unminimized in the same call.".into(),
        );
    }
    Ok(())
}

pub async fn reconcile_verdict(input: ReconcileInput) -> Result<Value, String> {
    reconcile_verdict_with_gh(input, Path::new("gh")).await
}

pub async fn reconcile_verdict_with_gh(
    input: ReconcileInput,
    gh_bin: &Path,
) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    if !login.eq_ignore_ascii_case(&input.expected_login) {
        return Err(format!(
            "Active gh account '{login}' does not match expected_login '{}'.",
            input.expected_login
        ));
    }

    let all_ids = collect_unique_ids(&input);
    let inspect = fetch_inspect_state(gh_bin, &host, &input, &all_ids, &login).await?;
    let subject = &inspect["repository"]["issueOrPullRequest"];
    let subject_id = subject["id"]
        .as_str()
        .ok_or("Target issue or pull request is unavailable to the active gh account.")?;

    let reaction_outcome = sync_reactions(
        gh_bin,
        &host,
        subject_id,
        &subject["reactionGroups"],
        input.status_reaction.as_deref(),
    )
    .await?;

    if matches!(
        reaction_outcome["status"].as_str(),
        Some("failed" | "partial")
    ) {
        return Ok(json!({
            "message": "Reaction reconciliation failed. Comment visibility updates were skipped.",
            "host": host, "viewer": login, "targetUrl": subject["url"],
            "reactions": reaction_outcome, "minimized": [], "unminimized": []
        }));
    }
    let full_repo = format!("{}/{}", input.owner, input.repo);
    let (minimized, unminimized) =
        reconcile_comments(gh_bin, &host, &input, &inspect, &login, &full_repo).await;

    Ok(json!({
        "host": host,
        "viewer": login,
        "targetUrl": subject["url"],
        "reactions": reaction_outcome,
        "minimized": minimized,
        "unminimized": unminimized,
    }))
}

async fn reconcile_comments(
    gh_bin: &Path,
    host: &str,
    input: &ReconcileInput,
    inspect: &Value,
    login: &str,
    full_repo: &str,
) -> (Vec<Value>, Vec<Value>) {
    let minimized = apply_comment_changes(
        gh_bin,
        host,
        input.minimize_comment_ids.as_deref().unwrap_or_default(),
        &inspect["nodes"],
        login,
        full_repo,
        input.number,
        true,
    )
    .await;
    let unminimized = apply_comment_changes(
        gh_bin,
        host,
        input.unminimize_comment_ids.as_deref().unwrap_or_default(),
        &inspect["nodes"],
        login,
        full_repo,
        input.number,
        false,
    )
    .await;

    (minimized, unminimized)
}

fn collect_unique_ids(input: &ReconcileInput) -> Vec<String> {
    let mut all = Vec::new();
    for id in input
        .minimize_comment_ids
        .iter()
        .flatten()
        .chain(input.unminimize_comment_ids.iter().flatten())
    {
        if !all.contains(id) {
            all.push(id.clone());
        }
    }
    all
}

async fn fetch_inspect_state(
    gh_bin: &Path,
    host: &str,
    input: &ReconcileInput,
    ids: &[String],
    login: &str,
) -> Result<Value, String> {
    let has_ids = !ids.is_empty();
    let mut args = vec![
        "api".into(),
        "graphql".into(),
        "--hostname".into(),
        host.to_owned(),
        "-f".into(),
        format!("query={INSPECT_QUERY}"),
        "-f".into(),
        format!("owner={}", input.owner),
        "-f".into(),
        format!("repo={}", input.repo),
        "-F".into(),
        format!("number={}", input.number),
        "-F".into(),
        format!("hasIds={has_ids}"),
    ];
    if has_ids {
        for id in ids {
            args.extend(["-f".into(), format!("ids[]={id}")]);
        }
    } else {
        args.extend(["-f".into(), "ids[]=unused".into()]);
    }
    let response: Value = run_gh(gh_bin, &args, "inspecting target and comments").await?;
    Ok(verify_graphql_viewer(&response, login, "inspecting target and comments")?.clone())
}

async fn sync_reactions(
    gh_bin: &Path,
    host: &str,
    subject_id: &str,
    reaction_groups: &Value,
    requested: Option<&str>,
) -> Result<Value, String> {
    let Some(raw_target) = requested else {
        return Ok(json!({ "status": "unchanged" }));
    };
    let target = parse_reaction_target(raw_target)?;
    let desired = match target {
        ReactionTarget::Set(name) => Some(name),
        ReactionTarget::Clear => None,
    };
    let active_managed = current_managed_reactions(reaction_groups);
    let mut changes = Vec::new();
    let mut added = None;
    if let Some(wanted) = desired
        && !active_managed.iter().any(|item| item == wanted)
    {
        let outcome = mutate_reaction(gh_bin, host, subject_id, wanted, true).await;
        added = (outcome["status"] == "applied").then_some(wanted);
        changes.push(outcome);
    }
    let can_remove = changes.iter().all(|change| change["status"] == "applied");
    let mut removed = Vec::new();
    for conflicting in active_managed
        .iter()
        .filter(|name| Some(name.as_str()) != desired)
    {
        let outcome = if can_remove {
            mutate_reaction(gh_bin, host, subject_id, conflicting, false).await
        } else {
            json!({ "action": "remove", "reaction": conflicting, "status": "skipped",
                "reason": "The requested reaction could not be added." })
        };
        if outcome["status"] == "applied" {
            removed.push(conflicting);
        }
        changes.push(outcome);
    }
    Ok(json!({
        "status": reaction_sync_status(&changes),
        "desired": desired,
        "added": added,
        "removed": removed,
        "changes": changes,
    }))
}

fn reaction_sync_status(changes: &[Value]) -> &'static str {
    let count = changes
        .iter()
        .filter(|change| change["status"] == "applied")
        .count();
    match count {
        count if count == changes.len() => "synced",
        0 => "failed",
        _ => "partial",
    }
}

fn current_managed_reactions(reaction_groups: &Value) -> Vec<String> {
    reaction_groups
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| g["viewerHasReacted"] == true)
        .filter_map(|g| g["content"].as_str())
        .filter(|name| MANAGED_STATUS_REACTIONS.contains(name))
        .map(str::to_owned)
        .collect()
}

async fn mutate_reaction(
    gh_bin: &Path,
    host: &str,
    subject_id: &str,
    content: &str,
    add: bool,
) -> Value {
    let (mutation, payload, action) = if add {
        (ADD_REACTION_MUTATION, "addReaction", "add")
    } else {
        (REMOVE_REACTION_MUTATION, "removeReaction", "remove")
    };
    let args = [
        "api",
        "graphql",
        "--hostname",
        host,
        "-f",
        &format!("query={mutation}"),
        "-f",
        &format!("subjectId={subject_id}"),
        "-f",
        &format!("content={content}"),
    ];
    let reason = match run_gh::<Value>(gh_bin, &args, "updating reaction").await {
        Ok(response)
            if response["data"][payload]["reaction"]["content"] == content
                && response["errors"].as_array().is_none_or(Vec::is_empty) =>
        {
            return json!({ "action": action, "reaction": content, "status": "applied" });
        }
        Ok(_) => "GitHub did not confirm the requested reaction update.".into(),
        Err(reason) => reason,
    };
    json!({ "action": action, "reaction": content, "status": "failed", "reason": reason })
}

#[allow(clippy::too_many_arguments)]
async fn apply_comment_changes(
    gh_bin: &Path,
    host: &str,
    requested_ids: &[String],
    inspected_nodes: &Value,
    viewer: &str,
    expected_repo: &str,
    expected_number: i32,
    minimize: bool,
) -> Vec<Value> {
    let mut outcomes = Vec::with_capacity(requested_ids.len());
    for id in requested_ids {
        let outcome = process_single_comment(
            gh_bin,
            host,
            id,
            find_comment_node(inspected_nodes, id),
            viewer,
            expected_repo,
            expected_number,
            minimize,
        )
        .await;
        outcomes.push(outcome);
    }
    outcomes
}

fn find_comment_node<'a>(nodes: &'a Value, target_id: &str) -> Option<&'a Value> {
    nodes
        .as_array()?
        .iter()
        .find(|node| node["id"].as_str() == Some(target_id))
}

#[allow(clippy::too_many_arguments)]
async fn process_single_comment(
    gh_bin: &Path,
    host: &str,
    id: &str,
    node: Option<&Value>,
    viewer: &str,
    expected_repo: &str,
    expected_number: i32,
    minimize: bool,
) -> Value {
    if let Err(reason) =
        verify_comment_eligibility(node, viewer, expected_repo, expected_number, minimize)
    {
        return json!({ "id": id, "status": "skipped", "reason": reason });
    }
    let comment = node.unwrap();
    if comment["isMinimized"].as_bool() == Some(minimize) {
        return json!({
            "id": id,
            "url": comment["url"],
            "status": "unchanged",
            "isMinimized": minimize,
            "minimizedReason": comment["minimizedReason"],
        });
    }
    execute_comment_visibility_mutation(gh_bin, host, id, comment["url"].clone(), minimize).await
}

fn verify_comment_eligibility(
    node: Option<&Value>,
    viewer: &str,
    expected_repo: &str,
    expected_number: i32,
    minimize: bool,
) -> Result<(), &'static str> {
    let Some(comment) = node.filter(|n| n["__typename"] == "IssueComment") else {
        return Err("not_found");
    };
    let same_target = comment["issue"]["number"].as_i64() == Some(i64::from(expected_number))
        && comment["issue"]["repository"]["nameWithOwner"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case(expected_repo));
    if !same_target {
        return Err("wrong_issue_or_repo");
    }
    if !comment["author"]["login"]
        .as_str()
        .is_some_and(|author| author.eq_ignore_ascii_case(viewer))
    {
        return Err("not_authored_by_viewer");
    }
    verify_visibility_change(comment, minimize)
}

fn verify_visibility_change(comment: &Value, minimize: bool) -> Result<(), &'static str> {
    if comment["isMinimized"].as_bool() == Some(minimize) {
        return Ok(());
    }
    if minimize {
        return (comment["viewerCanMinimize"] == true)
            .then_some(())
            .ok_or("viewer_cannot_minimize");
    }
    let reason = comment["minimizedReason"].as_str().unwrap_or_default();
    if !reason.eq_ignore_ascii_case("outdated") {
        return Err("non_outdated_moderation_reason");
    }
    (comment["viewerCanUnminimize"] == true)
        .then_some(())
        .ok_or("viewer_cannot_unminimize")
}

async fn execute_comment_visibility_mutation(
    gh_bin: &Path,
    host: &str,
    id: &str,
    url: Value,
    minimize: bool,
) -> Value {
    let (mutation, payload_key, target_state) = if minimize {
        (MINIMIZE_MUTATION, "minimizedComment", true)
    } else {
        (UNMINIMIZE_MUTATION, "unminimizedComment", false)
    };
    let args = [
        "api",
        "graphql",
        "--hostname",
        host,
        "-f",
        &format!("query={mutation}"),
        "-f",
        &format!("subjectId={id}"),
    ];
    let payload_root = if minimize {
        "minimizeComment"
    } else {
        "unminimizeComment"
    };
    match run_gh::<Value>(gh_bin, &args, "updating comment visibility").await {
        Ok(res) if res["data"][payload_root][payload_key]["isMinimized"] == target_state => json!({
            "id": id,
            "url": url,
            "status": if minimize { "minimized" } else { "unminimized" },
            "isMinimized": target_state,
            "minimizedReason": res["data"][payload_root][payload_key]["minimizedReason"],
        }),
        Ok(_) => {
            json!({ "id": id, "url": url, "status": "failed", "reason": "verification_mismatch" })
        }
        Err(err) => json!({ "id": id, "url": url, "status": "failed", "reason": err }),
    }
}
