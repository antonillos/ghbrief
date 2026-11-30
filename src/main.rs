mod review;

use review::{ReviewInput, review_bundle};
use rmcp::{
    ServiceExt, handler::server::wrapper::Parameters, model::CallToolResult, tool, tool_router,
    transport::stdio,
};
use serde_json::json;
use tokio::sync::Semaphore;

struct Ghbrief {
    requests: Semaphore,
}

#[tool_router(server_handler)]
impl Ghbrief {
    #[tool(
        description = "Read PR metadata, checks, linked issues and review threads. Each section exposes a cursor when more entries exist.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    async fn pr_review_bundle(&self, Parameters(input): Parameters<ReviewInput>) -> CallToolResult {
        let Ok(_permit) = self.requests.try_acquire() else {
            return CallToolResult::structured_error(json!({
                "message": "Too many concurrent reviews. Retry shortly."
            }));
        };
        match review_bundle(input).await {
            Ok(bundle) => CallToolResult::structured(bundle),
            Err(message) => CallToolResult::structured_error(json!({ "message": message })),
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    Ghbrief {
        requests: Semaphore::new(4),
    }
    .serve(stdio())
    .await?
    .waiting()
    .await?;
    Ok(())
}
