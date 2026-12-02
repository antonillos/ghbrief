//! Changed-file list and compacted unified diff for the PR review bundle.
//!
//! Both sections are fetched only on the bundle's initial page and degrade
//! to an `unavailable` state instead of failing the whole bundle.

use std::path::Path;

use serde_json::{Value, json};

use crate::gh::{run_gh, run_gh_text};

/// Maximum file entries listed in the `changedFiles` section.
pub const FILES_LIST_LIMIT: usize = 200;
/// Maximum 100-entry pages fetched from the files endpoint, which caps at
/// 3,000 entries GitHub-side.
const FILE_PAGE_LIMIT: usize = 30;
/// Byte budget under which a file patch is included verbatim in the diff.
const PER_FILE_PATCH_BUDGET: usize = 4096;
/// Byte budget for the compacted diff body; files beyond it become
/// stats-only entries.
const DIFF_TOTAL_BUDGET: usize = 60_000;
/// Patch head and tail lines kept for over-budget files.
const PATCH_EDGE_LINES: usize = 15;
/// Filename used when a diff section carries no recognizable path.
const UNKNOWN_FILE: &str = "unknown";

/// Changed-file list section: unavailable with a message on fetch failure.
pub async fn changed_files_section(
    gh_bin: &Path,
    host: &str,
    owner: &str,
    repo: &str,
    number: i32,
    total: Option<u64>,
) -> Value {
    match fetch_changed_files(gh_bin, host, owner, repo, number).await {
        Ok(files) => project_changed_files_with_total(&files, total),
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
/// any short page or at GitHub's 3,000-entry cap through FILE_PAGE_LIMIT.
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
    project_changed_files_with_total(files, None)
}

fn project_changed_files_with_total(files: &[Value], total: Option<u64>) -> Value {
    let mut ranked: Vec<&Value> = files.iter().collect();
    ranked.sort_by(|left, right| file_name(left).cmp(file_name(right)));
    let clamped = ranked.len().min(FILES_LIST_LIMIT);
    let omitted = total.unwrap_or(0).max(ranked.len() as u64) - clamped as u64;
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
        let (entry, entry_bytes, entry_omitted, entry_truncated) =
            project_patch(&filename, section, total_lines);
        if entry_bytes > DIFF_TOTAL_BUDGET - used_bytes {
            used_bytes = DIFF_TOTAL_BUDGET;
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
    let edge_budget = (PER_FILE_PATCH_BUDGET - 100) / 2;
    let head_end = fitting_lines(lines.iter(), edge_budget);
    let tail_count = fitting_lines(lines[head_end..].iter().rev(), edge_budget);
    let tail_start = lines.len() - tail_count;
    let omitted = tail_start - head_end;
    let extract = format!(
        "{}\n... {omitted} of {total_lines} lines omitted ...\n{}",
        lines[..head_end].join("\n"),
        lines[tail_start..].join("\n"),
    );
    let entry = json!({
        "filename": filename,
        "totalLines": total_lines,
        "patch": extract,
        "bodyTruncated": true,
        "omittedLines": omitted,
    });
    (entry, extract.len(), omitted, true)
}

fn fitting_lines<'a>(lines: impl Iterator<Item = &'a &'a str>, mut remaining: usize) -> usize {
    lines
        .take(PATCH_EDGE_LINES)
        .take_while(|line| {
            let Some(next) = remaining.checked_sub(line.len() + 1) else {
                return false;
            };
            remaining = next;
            true
        })
        .count()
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

/// Read paths from the extended headers before inspecting the diff header.
fn patch_filename(section: &str) -> Option<String> {
    let mut lines = section.lines();
    let header = lines.next()?.strip_prefix("diff --git ")?;
    let mut source = None;
    for line in lines.take_while(|line| !line.starts_with("@@")) {
        if let Some(path) = line
            .strip_prefix("rename to ")
            .or_else(|| line.strip_prefix("copy to "))
        {
            return decode_git_path(path);
        }
        if let Some(path) = line.strip_prefix("--- ") {
            source = prefixed_path(path, "a/");
        }
        if let Some(path) = line.strip_prefix("+++ ") {
            return prefixed_path(path, "b/").or(source);
        }
    }
    diff_header_path(header)
}

fn diff_header_path(header: &str) -> Option<String> {
    if let Some(source) = header.strip_prefix('"') {
        let end = source.char_indices().find_map(|(index, ch)| {
            if ch != '"' {
                return None;
            }
            let escapes = source.as_bytes()[..index]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            (escapes % 2 == 0).then_some(index)
        })?;
        return prefixed_path(source.get(end + 2..)?, "b/");
    }
    if let Some((_, destination)) = header.split_once(" \"b/") {
        return prefixed_path(&format!("\"b/{destination}"), "b/");
    }
    let sides = || {
        header
            .match_indices(" b/")
            .map(|(index, _)| (&header[..index], &header[index + 1..]))
    };
    let (_, destination) = sides()
        .find(|(left, right)| left.strip_prefix("a/") == right.strip_prefix("b/"))
        .or_else(|| sides().next())?;
    prefixed_path(destination, "b/")
}

fn prefixed_path(path: &str, prefix: &str) -> Option<String> {
    let path = path.strip_suffix('\t').unwrap_or(path);
    Some(decode_git_path(path)?.strip_prefix(prefix)?.to_owned())
}

fn decode_git_path(path: &str) -> Option<String> {
    let Some(quoted) = path.strip_prefix('"') else {
        return Some(path.to_owned());
    };
    let mut bytes = quoted.strip_suffix('"')?.bytes();
    let mut decoded = Vec::new();
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'\\' {
            decode_escape(&mut bytes)?
        } else {
            byte
        };
        decoded.push(byte);
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

fn decode_escape(bytes: &mut std::str::Bytes<'_>) -> Option<u8> {
    let byte = bytes.next()?;
    if (b'0'..=b'3').contains(&byte) {
        let second = (bytes.next()? as char).to_digit(8)? as u8;
        let third = (bytes.next()? as char).to_digit(8)? as u8;
        return Some((byte - b'0') * 64 + second * 8 + third);
    }
    let index = b"abtnvfr\\\"".iter().position(|&escape| escape == byte)?;
    Some(b"\x07\x08\t\n\x0b\x0c\r\\\""[index])
}
