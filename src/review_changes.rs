//! Changed-file list and compacted unified diff for the PR review bundle.
//!
//! Both sections are fetched only on the bundle's initial page and degrade
//! to an `unavailable` state instead of failing the whole bundle.

use std::path::Path;

use serde_json::{Value, json};

use crate::gh::{clamp_utf8, run_gh, run_gh_text};

/// Maximum file entries listed in the `changedFiles` section.
pub const FILES_LIST_LIMIT: usize = 200;
/// Maximum 100-entry pages fetched from the files endpoint, which caps at
/// 300 entries GitHub-side.
const FILE_PAGE_LIMIT: usize = 3;
/// Byte budget under which a file patch is included verbatim in the diff.
const PER_FILE_PATCH_BUDGET: usize = 4096;
/// Byte budget for the compacted diff body; files beyond it become
/// stats-only entries.
const DIFF_TOTAL_BUDGET: usize = 60_000;
/// Patch head and tail lines kept for over-budget files.
const PATCH_EDGE_LINES: usize = 15;
/// Filename used when a diff section carries no recognizable path.
const UNKNOWN_FILE: &str = "unknown";
/// Marker appended when a projected patch text hit the byte budget.
const TRUNCATED_SUFFIX: &str = "\n... (truncated)";

/// Changed-file list section: unavailable with a message on fetch failure.
pub async fn changed_files_section(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    number: i32,
) -> Value {
    match fetch_changed_files(gh_bin, host, owner, repo, number).await {
        Ok(files) => project_changed_files(&files),
        Err(message) => json!({ "status": "unavailable", "message": message }),
    }
}

/// Compacted unified diff section: unavailable with a message on fetch
/// failure.
pub async fn diff_section(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    number: i32,
) -> Value {
    let endpoint = format!("repos/{owner}/{repo}/pulls/{number}");
    let args = [
        "api".to_owned(),
        "--hostname".to_owned(),
        host.to_owned(),
        "-H".to_owned(),
        "Accept: application/vnd.github.v3.diff".to_owned(),
        endpoint,
    ];
    match run_gh_text(gh_bin, &args, "reading the pull request diff").await {
        Ok(text) => compact_diff(&text),
        Err(message) => json!({ "status": "unavailable", "message": message }),
    }
}

/// Collect the PR files endpoint pages, 100 entries per page, stopping after
/// any short page or at GitHub's 300-entry cap through FILE_PAGE_LIMIT.
async fn fetch_changed_files(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    number: i32,
) -> Result<Vec<Value>, String> {
    let mut files = Vec::new();
    for page in 1..=FILE_PAGE_LIMIT {
        let endpoint =
            format!("repos/{owner}/{repo}/pulls/{number}/files?per_page=100&page={page}");
        let args = [
            "api".to_owned(),
            "--hostname".to_owned(),
            host.to_owned(),
            endpoint,
        ];
        let entries: Vec<Value> = run_gh(gh_bin, &args, "reading the changed file list").await?;
        let complete_page = entries.len() >= 100;
        files.extend(entries);
        if !complete_page {
            break;
        }
    }
    Ok(files)
}

/// Sort file entries by path and clamp the list to FILES_LIST_LIMIT.
pub fn project_changed_files(files: &[Value]) -> Value {
    let mut ranked: Vec<&Value> = files.iter().collect();
    ranked.sort_by(|left, right| file_name(left).cmp(file_name(right)));
    let clamped = ranked.len().min(FILES_LIST_LIMIT);
    let omitted = ranked.len() - clamped;
    let nodes: Vec<Value> = ranked[..clamped]
        .iter()
        .map(|file| {
            json!({
                "filename": file_name(file),
                "status": file["status"],
                "additions": file["additions"],
                "deletions": file["deletions"],
                "changes": file["changes"],
            })
        })
        .collect();
    let mut section = json!({ "status": "available", "nodes": nodes });
    if omitted > 0 {
        section["filesHaveMore"] = json!(true);
        section["omittedFiles"] = json!(omitted);
    }
    section
}

fn file_name(file: &Value) -> &str {
    file["filename"].as_str().unwrap_or_default()
}

/// Compact a unified diff: patches under the per-file budget verbatim,
/// head/tail extracts above it, stats-only entries once the overall budget
/// is spent, plus one truncation summary for the whole section.
pub fn compact_diff(diff: &str) -> Value {
    let mut files = Vec::new();
    let mut used_bytes = 0usize;
    let mut omitted_lines = 0usize;
    let mut truncated = false;
    for section in split_file_sections(diff) {
        let filename = patch_filename(section).unwrap_or_else(|| UNKNOWN_FILE.to_owned());
        let total_lines = section.lines().count();
        if used_bytes >= DIFF_TOTAL_BUDGET {
            omitted_lines += total_lines;
            truncated = true;
            files.push(json!({
                "filename": filename,
                "totalLines": total_lines,
                "bodyTruncated": true,
                "patchOmitted": true,
            }));
            continue;
        }
        let (entry, entry_bytes, entry_omitted, entry_truncated) =
            project_patch(&filename, section, total_lines);
        used_bytes += entry_bytes;
        omitted_lines += entry_omitted;
        truncated = truncated || entry_truncated;
        files.push(entry);
    }
    json!({
        "status": "available",
        "files": files,
        "diffTruncated": truncated,
        "diffOmittedLines": omitted_lines,
    })
}

/// Project one diff section: verbatim under the per-file budget, otherwise
/// a head/tail line extract with omission accounting. Returns the entry, the
/// bytes it contributes to the overall budget, the omitted line count and
/// whether truncation happened.
fn project_patch(filename: &str, section: &str, total_lines: usize) -> (Value, usize, usize, bool) {
    let verbatim = section.trim_end_matches('\n');
    if verbatim.len() <= PER_FILE_PATCH_BUDGET {
        let entry = json!({
            "filename": filename,
            "totalLines": total_lines,
            "patch": verbatim,
        });
        return (entry, verbatim.len(), 0, false);
    }
    let lines: Vec<&str> = section.lines().collect();
    let head_end = PATCH_EDGE_LINES.min(lines.len());
    let tail_start = lines.len().saturating_sub(PATCH_EDGE_LINES).max(head_end);
    let omitted = tail_start - head_end;
    let extract = format!(
        "{}\n... {omitted} of {total_lines} lines omitted ...\n{}",
        lines[..head_end].join("\n"),
        lines[tail_start..].join("\n"),
    );
    let extract = clamp_utf8(&extract, PER_FILE_PATCH_BUDGET, TRUNCATED_SUFFIX);
    let entry = json!({
        "filename": filename,
        "totalLines": total_lines,
        "patch": extract,
        "bodyTruncated": true,
        "omittedLines": omitted,
    });
    (entry, extract.len(), omitted, true)
}

/// Split a unified diff into per-file sections starting at `diff --git`.
fn split_file_sections(diff: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    if diff.starts_with("diff --git ") {
        starts.push(0);
    }
    let mut offset = 0;
    while let Some(found) = diff[offset..].find("\ndiff --git ") {
        let start = offset + found + 1;
        starts.push(start);
        offset = start + 1;
    }
    starts
        .iter()
        .enumerate()
        .map(|(index, &start)| {
            let end = starts.get(index + 1).map_or(diff.len(), |&next| next);
            &diff[start..end]
        })
        .collect()
}

/// Best-effort path from a diff section (ASCII bytes): prefer `+++/---`
/// header sides, falling back to the destination path in the `diff --git`
/// header for rename-only sections and `unknown` when neither is present.
fn patch_filename(section: &str) -> Option<String> {
    let header = section
        .lines()
        .find(|line| line.starts_with("diff --git "))
        .and_then(|line| String::from_utf8(line.bytes().collect::<Vec<u8>>()).ok())
        .or_else(|| section.lines().next().map(str::to_owned))?;
    let mut sides = header
        .split_ascii_whitespace()
        .skip(2)
        .map(Path::new)
        .filter_map(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned());
    let destination = sides.next();
    sides.next().or(destination)
}
