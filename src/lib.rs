pub mod board;
pub mod ci;
pub mod ci_logs;
pub mod ci_runs;
pub mod dispatch;
pub mod gh;
pub mod reconcile;
pub mod review;
pub mod review_changes;
pub mod scan;
pub mod triage;

use board::{BoardScanInput, board_scan};
use ci::{CiFailuresInput, ci_failures};
use ci_logs::{CiLogsInput, ci_logs};
use ci_runs::{CiRunStatusInput, CiRunsInput, ci_run_status, ci_runs};
use dispatch::{DispatchScanInput, dispatch_scan};
use reconcile::{ReconcileInput, reconcile_verdict};
use review::{ReviewInput, review_bundle};
use rmcp::{handler::server::wrapper::Parameters, model::CallToolResult, tool, tool_router};
use scan::{IssueDispatchScanInput, issue_dispatch_scan};
use serde_json::json;
use tokio::sync::Semaphore;
use triage::{IssueTriageInput, issue_triage_bundle};

pub struct Ghbrief {
    requests: Semaphore,
}

impl Default for Ghbrief {
    fn default() -> Self {
        Self::new(4)
    }
}

impl Ghbrief {
    pub fn new(max_concurrent_requests: usize) -> Self {
        Self {
            requests: Semaphore::new(max_concurrent_requests),
        }
    }

    fn acquire_or_error(
        &self,
        busy_message: &str,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, CallToolResult> {
        self.requests
            .try_acquire()
            .map_err(|_| CallToolResult::structured_error(json!({ "message": busy_message })))
    }
}

#[tool_router(server_handler)]
impl Ghbrief {
    #[tool(
        description = "Read PR metadata, checks, linked issues and review threads, plus the changed-file list and a compacted unified diff on the initial page. Each section exposes a cursor when more entries exist.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn pr_review_bundle(
        &self,
        Parameters(input): Parameters<ReviewInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent reviews. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(review_bundle(input).await)
    }

    #[tool(
        description = "Scan open pull requests in creation order with bump/code classification, live base comparison, active viewer reactions, latest viewer review and head check state.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn pr_dispatch_scan(
        &self,
        Parameters(input): Parameters<DispatchScanInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(dispatch_scan(input).await)
    }

    #[tool(
        description = "Scan open issues with a stable FNV-1a fingerprint over title, body and non-reviewer comments for scheduled triage dedup, returning only counts and the hex fingerprint per issue.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn issue_dispatch_scan(
        &self,
        Parameters(input): Parameters<IssueDispatchScanInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(issue_dispatch_scan(input).await)
    }

    #[tool(
        description = "Read issue triage context: native status, hierarchy, dependencies, linked PRs, compacted ProjectV2 fields, comments and deduplicated timeline references.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn issue_triage_bundle(
        &self,
        Parameters(input): Parameters<IssueTriageInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(issue_triage_bundle(input).await)
    }

    #[tool(
        description = "Read failing CI jobs on a pull request head with extracted log evidence: final test summary, delimited failure block and error signature matches with context.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn ci_failures(
        &self,
        Parameters(input): Parameters<CiFailuresInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(ci_failures(input).await)
    }

    #[tool(
        description = "Read compact CI log evidence for a workflow run's failed jobs or a single job: final test summary, delimited failure block and error signature matches with context.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn ci_logs(&self, Parameters(input): Parameters<CiLogsInput>) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(ci_logs(input).await)
    }

    #[tool(
        description = "Find GitHub Actions workflow runs by full commit SHA with optional event, branch and workflow filters.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn ci_runs(&self, Parameters(input): Parameters<CiRunsInput>) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(ci_runs(input).await)
    }

    #[tool(
        description = "Read workflow run and job status for a single attempt, including active steps, without fetching logs.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn ci_run_status(
        &self,
        Parameters(input): Parameters<CiRunStatusInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(ci_run_status(input).await)
    }

    #[tool(
        description = "Scan ProjectV2 issue and pull request titles, states and compacted fields for conflict screening. Filter by repository, one or more statuses, or a title substring.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn board_scan(
        &self,
        Parameters(input): Parameters<BoardScanInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(board_scan(input).await)
    }

    #[tool(
        description = "Synchronize review-status reactions (eyes/+1/-1/confused/clear) and reconcile viewer-owned OUTDATED comments on an issue or PR. Returns outcomes for individual updates.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    pub async fn verdict_reconcile(
        &self,
        Parameters(input): Parameters<ReconcileInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        match reconcile_verdict(input).await {
            Ok(outcome) if outcome.get("message").is_some() => {
                CallToolResult::structured_error(outcome)
            }
            result => into_tool_result(result),
        }
    }
}

fn into_tool_result(result: Result<serde_json::Value, String>) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(message) => CallToolResult::structured_error(json!({ "message": message })),
    }
}
