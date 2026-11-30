use ghbrief::Ghbrief;
use rmcp::{ServiceExt, transport::stdio};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    Ghbrief::default().serve(stdio()).await?.waiting().await?;
    Ok(())
}
