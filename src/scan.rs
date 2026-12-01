use std::{collections::BTreeSet, path::Path};

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::gh::{
    active_login, normalize_host, run_gh, validate_optional_cursor, validate_repo_target,
    verify_graphql_viewer,
};

const QUERY: &str = include_str!("scan.graphql");
const COMMENTS_QUERY: &str = r"
    query($owner: String!, $repo: String!, $number: Int!, $cursor: String!) {
      viewer { login }
      repository(owner: $owner, name: $repo) {
        issue(number: $number) {
          comments(first: 100, after: $cursor) {
            pageInfo { hasNextPage endCursor }
            nodes { databaseId: fullDatabaseId updatedAt body author { __typename login } }
          }
        }
      }
    }
";

/// FNV-1a 64-bit offset basis and prime, matching the reference algorithm.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueDispatchScanInput {
    pub owner: String,
    pub repo: String,
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
    /// Continue open issues from the previous page's endCursor.
    pub cursor: Option<String>,
    /// GitHub login whose comments are excluded from the fingerprint.
    /// Defaults to the active gh account.
    pub reviewer_login: Option<String>,
}

impl IssueDispatchScanInput {
    pub fn validate(&self, host: &str) -> Result<(), String> {
        validate_repo_target(&self.owner, &self.repo, host)?;
        validate_optional_cursor(self.cursor.as_deref())
    }
}

pub async fn issue_dispatch_scan(
    input: IssueDispatchScanInput,
) -> Result<serde_json::Value, String> {
    issue_dispatch_scan_with_gh(input, Path::new("gh")).await
}

pub async fn issue_dispatch_scan_with_gh(
    input: IssueDispatchScanInput,
    gh_bin: &Path,
) -> Result<serde_json::Value, String> {
    let host = normalize_host(input.host.as_deref());
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let reviewer = input
        .reviewer_login
        .clone()
        .unwrap_or_else(|| login.clone());
    let args = scan_args(&input, &host);

    let response: Value = run_gh(gh_bin, &args, "scanning open issues").await?;
    let data = verify_graphql_viewer(&response, &login, "scanning open issues")?;
    let connection = data["repository"]["issues"]
        .as_object()
        .cloned()
        .ok_or("Repository issues are unavailable to the active gh account.")?;

    let nodes = connection["nodes"].as_array().cloned().unwrap_or_default();
    let mut issues = Vec::with_capacity(nodes.len());
    for mut node in nodes {
        complete_comments(&mut node, &input, gh_bin, &host, &login).await?;
        issues.push(shape_issue(node, &reviewer)?);
    }

    Ok(json!({
        "host": host,
        "viewer": login,
        "reviewerLogin": reviewer,
        "issues": {
            "nodes": issues,
            "pageInfo": connection.get("pageInfo").cloned().unwrap_or(Value::Null),
        }
    }))
}

fn scan_args(input: &IssueDispatchScanInput, host: &str) -> Vec<String> {
    let mut args = vec![
        "api".to_owned(),
        "graphql".to_owned(),
        "--hostname".to_owned(),
        host.to_owned(),
        "-f".to_owned(),
        format!("query={QUERY}"),
        "-f".to_owned(),
        format!("owner={}", input.owner),
        "-f".to_owned(),
        format!("repo={}", input.repo),
    ];
    if let Some(cursor) = &input.cursor {
        args.extend(["-f".to_owned(), format!("cursor={cursor}")]);
    }
    args
}

async fn complete_comments(
    issue: &mut Value,
    input: &IssueDispatchScanInput,
    gh_bin: &Path,
    host: &str,
    login: &str,
) -> Result<(), String> {
    let mut page = issue["comments"]["pageInfo"].clone();
    let mut seen = BTreeSet::new();
    while page["hasNextPage"] == true {
        let cursor = page["endCursor"]
            .as_str()
            .filter(|cursor| !cursor.is_empty() && seen.insert(cursor.to_string()))
            .ok_or("GitHub did not advance issue comment pagination.")?;
        let number = issue["number"].as_i64().ok_or("Issue number is missing.")?;
        let args = [
            "api",
            "graphql",
            "--hostname",
            host,
            "-f",
            &format!("query={COMMENTS_QUERY}"),
            "-f",
            &format!("owner={}", input.owner),
            "-f",
            &format!("repo={}", input.repo),
            "-F",
            &format!("number={number}"),
            "-f",
            &format!("cursor={cursor}"),
        ];
        let response: Value = run_gh(gh_bin, &args, "reading the next issue comment page").await?;
        let data = verify_graphql_viewer(&response, login, "reading the next issue comment page")?;
        let comments = &data["repository"]["issue"]["comments"];
        let nodes = comments["nodes"]
            .as_array()
            .ok_or("Issue comment page is missing.")?;
        let accumulated = issue["comments"]["nodes"]
            .as_array_mut()
            .ok_or("Initial issue comment page is missing.")?;
        accumulated.extend(nodes.iter().cloned());
        page = comments["pageInfo"].clone();
        if !page["hasNextPage"].is_boolean() {
            return Err("Issue comment pagination state is missing.".into());
        }
    }
    Ok(())
}

fn shape_issue(mut issue: Value, reviewer: &str) -> Result<Value, String> {
    let (title, body) = (issue["title"].clone(), issue["body"].clone());
    let issue_type = issue["issueType"]["name"].clone();
    let labels: Vec<String> = issue["labels"]["nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|label| label["name"].as_str().map(str::to_owned))
        .collect();
    // The query requests at most 10 labels, but the response contract in the
    // README ("up to 10 names") must hold regardless of the server payload.
    let mut labels = labels;
    labels.truncate(10);
    let label_total = issue["labels"]["totalCount"].as_i64().unwrap_or_default();
    let comments = issue["comments"].as_object().cloned().unwrap_or_default();
    let nodes: Vec<Value> = comments["nodes"].as_array().cloned().unwrap_or_default();

    let mut selected: Vec<(i64, String, String)> = nodes
        .iter()
        .filter(|comment| !is_reviewer(comment, reviewer))
        .map(|comment| {
            let raw = &comment["databaseId"];
            let id = raw
                .as_i64()
                .or_else(|| raw.as_str()?.parse().ok())
                .ok_or("Missing or invalid issue comment ID.")?;
            Ok((
                id,
                comment["updatedAt"].as_str().unwrap_or_default().to_owned(),
                comment["body"].as_str().unwrap_or_default().to_owned(),
            ))
        })
        .collect::<Result<_, String>>()?;
    selected.sort_by_key(|(id, _, _)| *id);

    let fingerprint = fingerprint(&title, &body, &selected);
    if let Some(map) = issue.as_object_mut() {
        map.insert("issueType".into(), issue_type);
        map.insert("labels".into(), json!(labels));
        map.insert(
            "labelsHaveMore".into(),
            json!(label_total > labels.len() as i64),
        );
        map.insert("commentCount".into(), json!(comments["totalCount"]));
        map.insert(
            "commentsHaveNextPage".into(),
            json!(comments["pageInfo"]["hasNextPage"]),
        );
        map.insert(
            "commentsCursor".into(),
            json!(comments["pageInfo"]["endCursor"]),
        );
        map.insert("fingerprint".into(), json!(fingerprint));
        map.remove("comments");
        map.remove("body");
        map.remove("title");
    }
    Ok(issue)
}

fn is_reviewer(comment: &Value, reviewer: &str) -> bool {
    let author = &comment["author"];
    if author["__typename"] == "Bot" {
        return false;
    }
    author["login"]
        .as_str()
        .is_some_and(|login| login.eq_ignore_ascii_case(reviewer))
}

fn fingerprint(title: &Value, body: &Value, comments: &[(i64, String, String)]) -> String {
    let serialized = canonical_json(title, body, comments);
    format!("{:016x}", fnv1a_64(serialized.as_bytes()))
}

/// Build the canonical JSON string matching JavaScript's JSON.stringify for
/// the defined object shape: fixed key order, escaped strings and no spaces.
fn canonical_json(title: &Value, body: &Value, comments: &[(i64, String, String)]) -> String {
    let mut out = String::from("{\"title\":");
    out.push_str(&json_string(title.as_str().unwrap_or_default()));
    out.push_str(",\"body\":");
    out.push_str(&json_string(body.as_str().unwrap_or("")));
    out.push_str(",\"issueEditRevision\":null,\"comments\":[");
    for (index, (id, updated_at, body)) in comments.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"id\":{id},\"updatedAt\":{},\"body\":{}}}",
            json_value(updated_at, |value| value.is_empty()),
            json_string(body),
        ));
    }
    out.push_str("]}");
    out
}

fn json_value(raw: &str, empty: impl Fn(&str) -> bool) -> String {
    if empty(raw) {
        "null".to_owned()
    } else {
        json_string(raw)
    }
}

const JSON_ESCAPES: &[(char, &str)] = &[
    ('"', "\\\""),
    ('\\', "\\\\"),
    ('\n', "\\n"),
    ('\r', "\\r"),
    ('\t', "\\t"),
    ('\u{8}', "\\b"),
    ('\u{c}', "\\f"),
];

fn json_string(raw: &str) -> String {
    let mut encoded = String::with_capacity(raw.len() + 2);
    encoded.push('"');
    for character in raw.chars() {
        if let Some((_, escape)) = JSON_ESCAPES.iter().find(|(c, _)| *c == character) {
            encoded.push_str(escape);
        } else if (character as u32) < 0x20 {
            encoded.push_str(&format!("\\u{:04x}", character as u32));
        } else {
            encoded.push(character);
        }
    }
    encoded.push('"');
    encoded
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}
