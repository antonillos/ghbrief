use ghbrief::review_changes::{FILES_LIST_LIMIT, compact_diff, project_changed_files};
use serde_json::{Value, json};

fn sample_file(name: &str, status: &str, additions: i64, deletions: i64) -> Value {
    json!({
        "filename": name,
        "status": status,
        "additions": additions,
        "deletions": deletions,
        "changes": additions + deletions,
    })
}

#[test]
fn changed_files_sort_by_path_and_clamp_with_omitted_count() {
    let mut files: Vec<Value> = (0..FILES_LIST_LIMIT + 5)
        .map(|index| sample_file(&format!("item{index:03}.txt"), "modified", 1, 0))
        .collect();
    files.push(sample_file("z-last.txt", "added", 1, 0));

    let section = project_changed_files(&files);

    assert_eq!(section["status"], "available");
    let nodes = section["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), FILES_LIST_LIMIT);
    assert_eq!(section["filesHaveMore"], true);
    assert_eq!(section["omittedFiles"], 6);
    assert_eq!(nodes[0]["filename"], "item000.txt");
    assert_eq!(nodes[0]["changes"], 1);
    let last = FILES_LIST_LIMIT - 1;
    assert_eq!(nodes[last]["filename"], format!("item{last:03}.txt"));
    assert!(nodes.iter().all(|node| node.get("filename").is_some()));
}

#[test]
fn changed_files_unclamped_list_has_no_more_flag() {
    let files = [
        sample_file("b.txt", "modified", 2, 1),
        sample_file("a.txt", "added", 7, 0),
        sample_file("a.txt", "removed", 0, 4),
    ];

    let section = project_changed_files(&files);

    let nodes = section["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0]["filename"], "a.txt");
    assert_eq!(nodes[0]["status"], "added");
    assert_eq!(nodes[1]["filename"], "a.txt");
    assert_eq!(nodes[1]["status"], "removed");
    assert_eq!(nodes[2]["filename"], "b.txt");
    assert!(section.get("filesHaveMore").is_none());
    assert!(section.get("omittedFiles").is_none());
}

fn file_section(filename: &str, content_lines: &[&str]) -> String {
    let mut section = format!(
        "diff --git a/{filename} b/{filename}\nindex 111..222 100644\n--- a/{filename}\n+++ b/{filename}\n@@ -1,3 +1,3 @@\n"
    );
    section.push_str(&content_lines.join("\n"));
    section.push('\n');
    section
}

#[test]
fn compact_diff_keeps_under_budget_patches_verbatim() {
    let diff = file_section("small.rs", &[" context", "-old", "+new"]);

    let section = compact_diff(&diff);

    assert_eq!(section["status"], "available");
    assert_eq!(section["diffTruncated"], false);
    assert_eq!(section["diffOmittedLines"], 0);
    let files = section["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["filename"], "small.rs");
    assert!(files[0]["totalLines"].as_u64().unwrap() > 0);
    assert_eq!(files[0]["patch"], diff.trim_end_matches('\n'));
}

fn truncated_big_section(payload: &str) -> String {
    let mut lines: Vec<&str> = vec![" context"];
    lines.extend(std::iter::repeat_n(payload, 500));
    let mut big = String::from(
        "diff --git a/big.txt b/big.txt\nindex 111..222 100644\n--- a/big.txt\n+++ b/big.txt\n@@ -1,3 +1,600 @@\n",
    );
    big.push_str(&lines.join("\n"));
    big.push('\n');
    big
}

#[test]
fn compact_diff_truncates_over_budget_files_with_head_tail_and_omitted_lines() {
    let payload = "+payload line 0123456789";
    let small = file_section("small.rs", &[" context", "-old", "+new"]);
    let diff = format!("{}{small}", truncated_big_section(payload));

    let section = compact_diff(&diff);

    assert_eq!(section["diffTruncated"], true);
    let files = section["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_truncated_head_tail_payload(&files[0], payload);
    assert_eq!(section["diffOmittedLines"], files[0]["omittedLines"]);
    assert_eq!(files[1]["filename"], "small.rs");
    assert_eq!(files[1]["bodyTruncated"], Value::Null);
    assert_eq!(files[1]["patch"], small.trim_end_matches('\n'));
}

fn assert_truncated_head_tail_payload(entry: &Value, payload: &str) {
    assert_eq!(entry["filename"], "big.txt");
    assert_eq!(entry["bodyTruncated"], true);
    let patch = entry["patch"].as_str().unwrap();
    assert!(patch.contains(" context"));
    assert!(patch.contains(payload));
    assert!(patch.contains("lines omitted ..."));
    assert!(patch.len() <= 4096);
}

#[test]
fn compact_diff_budget_exhaustion_leaves_stats_only_entries() {
    // 80 files with 4–5 KB patches. Each truncates to a ~2.2 KB head/tail
    // extract, so the 60 KB overall budget is exhausted around file 28 and
    // the rest become stats-only entries, ending with stats.txt.
    let section = compact_diff(&exhausted_diff());
    assert_beyond_budget_projection(&section);
}

fn exhausted_diff() -> String {
    let mut diff = String::new();
    let long_line = "+content payload line with padding 0123456789";
    for index in 0..80 {
        let padding = " 0123456789".repeat(4);
        diff.push_str(&format!("diff --git a/f{index}.txt b/f{index}.txt\n--- a/f{index}.txt\n+++ b/f{index}.txt\n@@ -1,2 +1,62 @@\n"));
        diff.push_str(&format!("{long_line}{padding} {index}\n").repeat(60));
    }
    diff.push_str(&file_section("stats.txt", &["+tiny change"]));
    diff
}

fn assert_beyond_budget_projection(section: &Value) {
    assert_eq!(section["diffTruncated"], true);
    assert!(section["diffOmittedLines"].as_u64().unwrap() > 4000);
    let files = section["files"].as_array().unwrap();
    assert_eq!(files.len(), 81);
    let patch_bytes: usize = files
        .iter()
        .filter_map(|file| file["patch"].as_str())
        .map(str::len)
        .sum();
    assert!(patch_bytes <= 60_000);
    let stats_only: Vec<&Value> = files
        .iter()
        .filter(|file| file["patchOmitted"] == true)
        .collect();
    assert!(stats_only.len() >= 50, "expected many stats-only files");
    assert!(stats_only.iter().all(|entry| {
        entry["patch"].is_null()
            && entry["bodyTruncated"] == true
            && entry["totalLines"].as_u64().unwrap() > 0
    }));
    let last = &files[files.len() - 1];
    assert_eq!(last["filename"], "stats.txt");
    assert_eq!(last["patchOmitted"], true);
}

#[test]
fn compact_diff_maps_renames_deletions_and_unnamed_sections() {
    let rename = "diff --git a/old-name.rs b/new-name.rs\nsimilarity index 90%\nrename from old-name.rs\nrename to new-name.rs";
    let delete =
        "diff --git a/gone.rs b/gone.rs\ndeleted file mode 100644\n--- a/gone.rs\n+++ /dev/null";
    let unnamed = "diff --git a/./x b/./x\nindex 111..222 100644";

    let section = compact_diff(&format!("{rename}\n{delete}\n{unnamed}"));

    let files = section["files"].as_array().unwrap();
    assert_eq!(files[0]["filename"], "new-name.rs");
    assert_eq!(files[1]["filename"], "gone.rs");
    assert_eq!(files[2]["filename"], "./x");
    assert_eq!(section["diffTruncated"], false);
}

#[test]
fn compact_diff_preserves_full_and_quoted_paths() {
    let first = file_section("src/lib.rs", &["+source"]);
    let second = file_section("tests/lib.rs", &["+test"]);
    let spaced = file_section("docs/my file.md", &["+text"]);
    let quoted = concat!(
        r#"diff --git "a/docs/\303\251.txt" "b/docs/\303\251.txt""#,
        "\nnew file mode 100644\n"
    );
    let section = compact_diff(&format!("{first}{second}{spaced}{quoted}"));
    let files = section["files"].as_array().unwrap();
    assert_eq!(files[0]["filename"], "src/lib.rs");
    assert_eq!(files[1]["filename"], "tests/lib.rs");
    assert_eq!(files[2]["filename"], "docs/my file.md");
    assert_eq!(files[3]["filename"], "docs/é.txt");
}

#[test]
fn compact_diff_keeps_the_tail_after_an_oversized_line() {
    let oversized = format!("+{}", "x".repeat(5000));
    let input = file_section("file.txt", &[&oversized, "+tail"]);
    let section = compact_diff(&input);
    let entry = &section["files"][0];
    assert!(entry["patch"].as_str().unwrap().ends_with("+tail"));
    assert_eq!(entry["omittedLines"], 1);
    assert_eq!(section["diffOmittedLines"], 1);
}

#[test]
fn compact_diff_empty_input_returns_empty_available_section() {
    let section = compact_diff("");
    assert_eq!(section["status"], "available");
    assert_eq!(section["files"].as_array().unwrap().len(), 0);
    assert_eq!(section["diffTruncated"], false);
    assert_eq!(section["diffOmittedLines"], 0);
}
