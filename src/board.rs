use std::path::Path;

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::gh::{
    active_login, normalize_host, run_gh, validate_optional_cursor, validate_repo_target,
    verify_graphql_viewer,
};

const QUERY: &str = include_str!("board.graphql");

/// Page size for board items; balances round trips against response size.
const PAGE_SIZE: i64 = 100;

#[derive(Deserialize, JsonSchema, Clone)]
#[serde(deny_unknown_fields)]
pub struct BoardScanInput {
    /// Organization login that owns the project.
    pub org: String,
    /// ProjectV2 number shown in the board URL.
    /// @format int32 @integer
    pub number: i64,
    /// GitHub hostname. Defaults to github.com.
    pub host: Option<String>,
    /// Only items whose content repository matches (nameWithOwner or repo
    /// name as typed, case-insensitive).
    pub repository: Option<String>,
    /// Only items with this single-select Status field value (case-insensitive).
    pub status: Option<String>,
    /// Match any of these single-select Status values, case-insensitively.
    /// Supply at least one value. Mutually exclusive with status.
    pub statuses: Option<Vec<String>>,
    /// Case-insensitive substring of the issue or pull request title.
    pub title_contains: Option<String>,
    /// Continue items from the previous page's endCursor.
    pub cursor: Option<String>,
}

impl BoardScanInput {
    pub fn validate(&self, host: &str) -> Result<(), String> {
        validate_repo_target(&self.org, "ok", host)?;
        validate_optional_cursor(self.cursor.as_deref())?;
        if let Some(repository) = &self.repository
            && repository.is_empty()
        {
            return Err("Supply a non-empty repository filter.".into());
        }
        self.validate_search_filters()
    }

    fn validate_search_filters(&self) -> Result<(), String> {
        if let Some(statuses) = &self.statuses {
            if self.status.is_some() {
                return Err("Supply either status or statuses.".into());
            }
            if statuses.is_empty() || statuses.iter().any(|status| status.trim().is_empty()) {
                return Err("Supply at least one status, with no blank values.".into());
            }
        }
        if self
            .title_contains
            .as_deref()
            .is_some_and(|title| title.trim().is_empty())
        {
            return Err("Supply a non-empty title_contains filter.".into());
        }
        Ok(())
    }

    fn wanted_statuses(&self) -> Option<&[String]> {
        self.statuses
            .as_deref()
            .or_else(|| self.status.as_ref().map(std::slice::from_ref))
    }
}

pub async fn board_scan(input: BoardScanInput) -> Result<Value, String> {
    board_scan_with_gh(input, Path::new("gh")).await
}

/// Hard stop for automatic follow-up pages so a broad filter cannot sweep a
/// whole board unbounded; the caller continues with the returned cursor.
const AUTO_PAGE_LIMIT: usize = 5;

pub async fn board_scan_with_gh(input: BoardScanInput, gh_bin: &Path) -> Result<Value, String> {
    let host = normalize_host(input.host.as_deref());
    input.validate(&host)?;
    let login = active_login(gh_bin, &host).await?;
    let title_contains = input.title_contains.as_deref().map(str::to_lowercase);
    let auto_page =
        input.repository.is_some() || input.wanted_statuses().is_some() || title_contains.is_some();

    let mut items: Vec<Value> = Vec::new();
    let mut cursor = input.cursor.clone();
    let mut title = Value::Null;
    let mut total_items = 0i64;
    let mut page_info = Value::Null;
    for _ in 0..AUTO_PAGE_LIMIT {
        let mut page_input = input.clone();
        page_input.cursor = cursor.take();
        let response: Value = run_gh(
            gh_bin,
            &board_args(&page_input, &host),
            "scanning project board items",
        )
        .await?;
        let data = verify_graphql_viewer(&response, &login, "scanning project board items")?;
        let project = data["organization"]["projectV2"]
            .as_object()
            .cloned()
            .ok_or("ProjectV2 is unavailable to the active gh account.")?;
        title = project["title"].clone();
        total_items = project["items"]["totalCount"].as_i64().unwrap_or_default();
        page_info = project["items"]["pageInfo"].clone();
        let nodes = project["items"]["nodes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        items.extend(
            nodes
                .into_iter()
                .filter_map(|node| shape_item(node, &input, title_contains.as_deref())),
        );
        if page_info["hasNextPage"] != true {
            break;
        }
        cursor = page_info["endCursor"].as_str().map(str::to_owned);
        if !auto_page {
            break;
        }
    }

    Ok(json!({
        "host": host,
        "viewer": login,
        "title": title,
        "totalItems": total_items,
        "items": {
            "nodes": items,
            "pageInfo": page_info,
            "nextCursor": cursor,
            "autoPaged": auto_page,
        },
    }))
}

/// Accept either the full `nameWithOwner` or the repo's short name, both
/// case-insensitively.
fn repository_matches(name_with_owner: &str, wanted: &str) -> bool {
    name_with_owner.eq_ignore_ascii_case(wanted)
        || name_with_owner
            .rsplit('/')
            .next()
            .is_some_and(|short| short.eq_ignore_ascii_case(wanted))
}

fn board_args(input: &BoardScanInput, host: &str) -> Vec<String> {
    let mut args = vec![
        "api".to_owned(),
        "graphql".to_owned(),
        "--hostname".to_owned(),
        host.to_owned(),
        "-f".to_owned(),
        format!("query={QUERY}"),
        "-f".to_owned(),
        format!("org={}", input.org),
        "-F".to_owned(),
        format!("number={}", input.number),
        "-F".to_owned(),
        format!("first={PAGE_SIZE}"),
        "-F".to_owned(),
        format!("includeTitle={}", input.title_contains.is_some()),
    ];
    if let Some(cursor) = &input.cursor {
        args.extend(["-f".to_owned(), format!("cursor={cursor}")]);
    }
    args
}

fn shape_item(node: Value, input: &BoardScanInput, title_contains: Option<&str>) -> Option<Value> {
    let content = &node["content"];
    let repo = content["repository"]["nameWithOwner"].as_str()?;
    if let Some(wanted) = input.repository.as_deref()
        && !repository_matches(repo, wanted)
    {
        return None;
    }
    let status = node["status"]["name"].as_str();
    if !status_matches(status, input.wanted_statuses()) {
        return None;
    }
    let title = content["title"].as_str();
    if !title_matches(title, title_contains) {
        return None;
    }
    let mut fields: Vec<(String, String)> = node["fieldValues"]["nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(field_entry)
        .collect();
    fields.sort();
    let mut item = json!({
        "type": content["__typename"],
        "number": content["number"],
        "state": content["state"],
        "repository": repo,
        "status": status,
        "fields": fields,
    });
    if title_contains.is_some() {
        item["title"] = json!(title);
    }
    Some(item)
}

fn status_matches(status: Option<&str>, wanted: Option<&[String]>) -> bool {
    wanted.is_none_or(|values| {
        status.is_some_and(|status| {
            let status = status.to_lowercase();
            values.iter().any(|value| value.to_lowercase() == status)
        })
    })
}

fn title_matches(title: Option<&str>, wanted: Option<&str>) -> bool {
    wanted.is_none_or(|wanted| title.is_some_and(|title| title.to_lowercase().contains(wanted)))
}

fn field_entry(entry: &Value) -> Option<(String, String)> {
    let field = entry["field"]["name"].as_str()?.to_owned();
    let field = if field == "Title" {
        return None;
    } else {
        field
    };
    let value = entry["name"]
        .as_str()
        .or(entry["text"].as_str())
        .or(entry["title"].as_str())?
        .to_owned();
    Some((field, value))
}
