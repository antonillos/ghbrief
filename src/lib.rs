pub mod board;
pub mod checkout;
pub mod ci;
pub mod ci_artifacts;
pub mod ci_logs;
pub mod ci_runs;
pub mod dispatch;
pub mod dispatch_lock;
mod effective_checks;
pub mod gh;
pub mod reconcile;
pub mod review;
pub mod review_changes;
pub mod scan;
pub mod triage;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use board::{BoardScanInput, board_scan};
use checkout::{
    CheckoutPreflightConfig, CheckoutPreflightInput, checkout_preflight as run_checkout_preflight,
};
use ci::{CiFailuresInput, ci_failures};
use ci_artifacts::{CiArtifactDownloadInput, CiArtifactsInput, ci_artifact_download, ci_artifacts};
use ci_logs::{CiLogsInput, ci_logs};
use ci_runs::{CiRunStatusInput, CiRunsInput, CiStatusInput, ci_run_status, ci_runs, ci_status};
use dispatch::{DispatchScanInput, dispatch_scan};
use dispatch_lock::{DispatchLockInput, dispatch_lock};
use gh::{WhoamiInput, whoami_with_gh};
use reconcile::{ReconcileInput, reconcile_verdict};
use review::{ReviewInput, review_bundle};
use rmcp::{
    ServerHandler,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, Icon, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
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

#[tool_handler]
impl ServerHandler for Ghbrief {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info.name = env!("CARGO_CRATE_NAME").into();
        info.server_info.version = env!("CARGO_PKG_VERSION").into();
        let icon = STANDARD.encode(include_bytes!("../mcp-icon.svg"));
        info.server_info.icons = Some(vec![
            Icon::new(format!("data:image/svg+xml;base64,{icon}"))
                .with_mime_type("image/svg+xml")
                .with_sizes(vec!["any".into()]),
        ]);
        info
    }
}

#[tool_router]
impl Ghbrief {
    #[tool(
        description = "Verify the active GitHub CLI account against the API viewer without a repository. Returns host and viewer.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn whoami(&self, Parameters(input): Parameters<WhoamiInput>) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(whoami_with_gh(input, std::path::Path::new("gh")).await)
    }

    #[tool(
        description = "Verify an authorized checkout and GitHub identities. SSH system mode uses trusted OpenSSH configuration: Match exec, proxy and local commands can execute, and the agent or keychain can be affected.",
        annotations(read_only_hint = false)
    )]
    pub async fn checkout_preflight(
        &self,
        Parameters(input): Parameters<CheckoutPreflightInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        checkout_preflight_from_env(input).await
    }

    #[tool(
        description = "Read PR metadata, viewer repository permission, checks, linked issues and review threads, plus the changed-file list and a compacted unified diff on the initial page. Each section exposes a cursor when more entries exist. checks.effectiveState discounts verified superseded cancellations. Check merge policy separately.",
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
        description = "Acquire, inspect, bind a reviewer to, persistently begin creation once, or explicitly release a persistent per-repository serial dispatcher lock. Requires checkout preflight; release and cancellation require caller confirmation; recover requires server approval for the exact status reservationId, an unbound lock and explicit stop and recovery confirmations. ghbrief never verifies OpenChamber.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true
        )
    )]
    pub async fn dispatch_lock(
        &self,
        Parameters(input): Parameters<DispatchLockInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        match dispatch_lock(input).await {
            Ok(value) => CallToolResult::structured(value),
            Err(message) => CallToolResult::structured_error(json!({ "message": message })),
        }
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
        description = "Read failing CI jobs on a pull request head with extracted log evidence: final test summary, delimited failure block and error signature matches with context. Workflow startup failures without job checks are outside this result.",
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
        description = "Read compact CI log evidence for a single job or workflow run. Set include_successful_jobs for successful jobs in a run. Returns test summaries, failure blocks and matching lines.",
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
        description = "List Actions artifacts by repository or run and optional name. Branch and SHA filters apply to each page. Follow nextPage.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn ci_artifacts(
        &self,
        Parameters(input): Parameters<CiArtifactsInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(ci_artifacts(input, std::path::Path::new("gh")).await)
    }

    #[tool(
        description = "Download an Actions artifact by ID into a new absolute .zip path. Existing files are preserved.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    pub async fn ci_artifact_download(
        &self,
        Parameters(input): Parameters<CiArtifactDownloadInput>,
    ) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(ci_artifact_download(input, std::path::Path::new("gh")).await)
    }

    #[tool(
        description = "Find GitHub Actions workflow runs by full commit SHA or branch with combinable event and workflow filters.",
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
        description = "Read GitHub's GraphQL statusCheckRollup for a PR number or Git ref, with optional expected_head_sha. Counts cover rollup contexts. Cancelled checks count as completed and can coexist with later successes. PRs include merge state. checks.effectiveState discounts verified superseded cancellations. Check merge policy separately.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    pub async fn ci_status(&self, Parameters(input): Parameters<CiStatusInput>) -> CallToolResult {
        let _permit = match self.acquire_or_error("Too many concurrent requests. Retry shortly.") {
            Ok(permit) => permit,
            Err(err) => return err,
        };
        into_tool_result(ci_status(input).await)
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

async fn checkout_preflight_from_env(input: CheckoutPreflightInput) -> CallToolResult {
    checkout_preflight_result(run_checkout_preflight_from_env(input).await)
}

async fn run_checkout_preflight_from_env(
    input: CheckoutPreflightInput,
) -> Result<serde_json::Value, checkout::CheckoutPreflightError> {
    let config = CheckoutPreflightConfig::from_env()?;
    run_checkout_preflight(input, &config).await
}

fn checkout_preflight_result(
    result: Result<serde_json::Value, checkout::CheckoutPreflightError>,
) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(error) => CallToolResult::structured_error(error.as_value()),
    }
}

fn into_tool_result(result: Result<serde_json::Value, String>) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(message) => CallToolResult::structured_error(json!({ "message": message })),
    }
}
