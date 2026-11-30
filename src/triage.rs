use std::{collections::BTreeMap, path::Path};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::gh::{
    active_login, normalize_actor_login, normalize_host, run_gh, validate_optional_cursor,
    validate_repo_target, verify_graphql_viewer,
};
use crate::review::is_single_line_slash_command;

const QUERY: &str = include_str!("triage.graphql");
const MINIMIZED_BODY_LIMIT: usize = 500;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueTriageInput {
    pub owner: String,
    pub repo: String,
    pub number: i32,
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
    /// Continue the comments section forward.
    pub comments_cursor: Option<String>,
    /// Continue the timelineItems section forward.
    pub timeline_cursor: Option<String>,
    /// Continue the subIssues section forward.
    pub sub_issues_cursor: Option<String>,
}

impl IssueTriageInput {
    pub fn is_initial_page(&self) -> bool {
        self.comments_cursor.is_none()
            && self.timeline_cursor.is_none()
            && self.sub_issues_cursor.is_none()
    }

    pub fn validate(&self, host: &str) -> Result<(), String> {
        if self.number <= 0 {
            return Err("Supply a GitHub owner, repository and positive issue number.".into());
        }
        validate_repo_target(&self.owner, &self.repo, host).map_err(|err| {
            if err == "Supply a valid GitHub owner and repository." {
                "Supply a GitHub owner, repository and positive issue number.".into()
            } else {
                err
            }
        })?;
        for cursor in [
            &self.comments_cursor,
            &self.timeline_cursor,
            &self.sub_issues_cursor,
        ] {
            validate_optional_cursor(cursor.as_deref())?;
        }
        Ok(())
    }
}

pub async fn issue_triage_bundle(input: IssueTriageInput) -> Result<Value, String> {
    issue_triage_bundle_with_gh(input, Path::new("gh")).await
}

pub async fn issue_triage_bundle_with_gh(
    input: IssueTriageInput,
    gh_bin: &Path,
) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let initial = input.is_initial_page();
    let args = build_triage_args(&input, &host);

    let response: Value = run_gh(gh_bin, &args, "reading issue triage data").await?;
    let data = verify_graphql_viewer(&response, &login, "reading issue triage data")?;
    let mut issue = data["repository"]["issue"]
        .as_object()
        .cloned()
        .ok_or("Issue is unavailable to the active gh account.")?;

    project_issue_sections(&mut issue, initial);

    Ok(json!({
        "host": host,
        "viewer": login,
        "issue": issue,
    }))
}

fn build_triage_args(input: &IssueTriageInput, host: &str) -> Vec<String> {
    let initial = input.is_initial_page();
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
        "-F".into(),
        format!("number={}", input.number),
    ];
    for (name, include) in [
        ("initial", initial),
        (
            "includeComments",
            initial || input.comments_cursor.is_some(),
        ),
        (
            "includeTimeline",
            initial || input.timeline_cursor.is_some(),
        ),
        (
            "includeSubIssues",
            initial || input.sub_issues_cursor.is_some(),
        ),
    ] {
        args.extend(["-F".into(), format!("{name}={include}")]);
    }
    for (name, cursor) in [
        ("comments", &input.comments_cursor),
        ("timeline", &input.timeline_cursor),
        ("subIssues", &input.sub_issues_cursor),
    ] {
        if let Some(cursor) = cursor {
            args.extend(["-f".into(), format!("{name}={cursor}")]);
        }
    }
    args
}

fn project_issue_sections(issue: &mut Map<String, Value>, initial: bool) {
    if initial {
        if let Some(author) = issue.get_mut("author") {
            normalize_actor_login(author);
        }
        flatten_labels_and_assignees(issue);
        compact_project_items(issue);
    }
    if let Some(comments) = issue
        .get_mut("comments")
        .and_then(|c| c["nodes"].as_array_mut())
    {
        comments.retain_mut(keep_and_compact_issue_comment);
    }
    if let Some(timeline) = issue.remove("timelineItems") {
        issue.insert("timelineReferences".into(), deduplicate_timeline(&timeline));
    }
}

fn flatten_labels_and_assignees(issue: &mut Map<String, Value>) {
    if let Some(labels) = issue.remove("labels") {
        let names: Vec<Value> = labels["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.get("name").cloned())
            .collect();
        issue.insert("labels".into(), json!(names));
    }
    if let Some(assignees) = issue.remove("assignees") {
        let logins: Vec<Value> = assignees["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.get("login").cloned())
            .collect();
        issue.insert("assignees".into(), json!(logins));
    }
}

fn compact_project_items(issue: &mut Map<String, Value>) {
    let Some(section) = issue.get_mut("projectItems") else {
        return;
    };
    let Some(nodes) = section["nodes"].as_array_mut() else {
        return;
    };
    for node in nodes.iter_mut() {
        let raw_fields = node["fieldValues"]["nodes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let fields = extract_project_fields(&raw_fields);
        if let Some(map) = node.as_object_mut() {
            map.remove("fieldValues");
            map.insert("fields".into(), json!(fields));
        }
    }
}

fn extract_project_fields(raw_fields: &[Value]) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for item in raw_fields {
        let Some(field_name) = item["field"]["name"].as_str() else {
            continue;
        };
        if field_name.eq_ignore_ascii_case("title") {
            continue;
        }
        if let Some(val) = project_field_scalar(item) {
            out.insert(field_name.to_owned(), val);
        }
    }
    out
}

fn project_field_scalar(item: &Value) -> Option<Value> {
    match item["__typename"].as_str()? {
        "ProjectV2ItemFieldSingleSelectValue" => item.get("name").cloned(),
        "ProjectV2ItemFieldIterationValue" => Some(json!({
            "title": item["title"],
            "startDate": item["startDate"],
        })),
        "ProjectV2ItemFieldTextValue" => item.get("text").cloned(),
        "ProjectV2ItemFieldDateValue" => item.get("date").cloned(),
        "ProjectV2ItemFieldNumberValue" => item.get("number").cloned(),
        _ => None,
    }
}

pub fn keep_and_compact_issue_comment(comment: &mut Value) -> bool {
    let body = comment["body"].as_str().unwrap_or_default();
    if is_single_line_slash_command(body.trim()) {
        return false;
    }
    if comment["isMinimized"] == true {
        let preview: String = body.chars().take(MINIMIZED_BODY_LIMIT).collect();
        if preview.len() < body.len() {
            comment["body"] = json!(preview);
            comment["bodyTruncated"] = json!(true);
        }
    }
    normalize_actor_login(&mut comment["author"]);
    true
}

pub fn deduplicate_timeline(timeline: &Value) -> Value {
    let nodes = timeline["nodes"].as_array().cloned().unwrap_or_default();
    let mut by_key: BTreeMap<String, Value> = BTreeMap::new();
    for event in &nodes {
        let Some((key, entry)) = extract_timeline_entry(event) else {
            continue;
        };
        merge_timeline_entry(&mut by_key, key, entry);
    }
    let items: Vec<Value> = by_key.into_values().collect();
    json!({
        "nodes": items,
        "pageInfo": timeline["pageInfo"],
    })
}

fn extract_timeline_entry(event: &Value) -> Option<(String, Value)> {
    let kind = event["__typename"].as_str()?;
    let (relation, subject, will_close) = match kind {
        "CrossReferencedEvent" => (
            "cross_referenced",
            &event["source"],
            event["willCloseTarget"].as_bool().unwrap_or(false),
        ),
        "ConnectedEvent" => ("connected", &event["subject"], false),
        "DisconnectedEvent" => ("disconnected", &event["subject"], false),
        "MarkedAsDuplicateEvent" => ("marked_as_duplicate", &event["canonical"], false),
        _ => return None,
    };
    let repo = subject["repository"]["nameWithOwner"].as_str()?;
    let number = subject["number"].as_i64()?;
    let key = format!("{repo}#{number}");
    let entry = json!({
        "key": key,
        "type": subject["__typename"],
        "repository": repo,
        "number": number,
        "title": subject["title"],
        "state": subject["state"],
        "stateReason": subject["stateReason"],
        "isDraft": subject["isDraft"],
        "merged": subject["merged"],
        "url": subject["url"],
        "willCloseTarget": will_close,
        "events": [relation],
        "latestEventAt": event["createdAt"],
    });
    Some((key, entry))
}

fn merge_timeline_entry(by_key: &mut BTreeMap<String, Value>, key: String, entry: Value) {
    let Some(existing) = by_key.get_mut(&key) else {
        by_key.insert(key, entry);
        return;
    };
    if entry["willCloseTarget"] == true {
        existing["willCloseTarget"] = json!(true);
    }
    if entry["latestEventAt"].as_str() > existing["latestEventAt"].as_str() {
        existing["latestEventAt"] = entry["latestEventAt"].clone();
    }
    if let (Some(events), Some(new_ev)) = (
        existing["events"].as_array_mut(),
        entry["events"][0].as_str(),
    ) && !events.iter().any(|e| e.as_str() == Some(new_ev))
    {
        events.push(json!(new_ev));
    }
}
