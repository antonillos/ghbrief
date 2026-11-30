# ghbrief

A local Rust MCP server for compact GitHub pull request review context.

Install Rust and GitHub CLI. Authenticate with `gh auth login`, then build with `cargo build --release`. Configure your MCP client to launch the absolute path to `target/release/ghbrief` over stdio. The client must have `gh` on its PATH.

Call `pr_review_bundle` with `{"owner":"octocat","repo":"example","number":42}`. Set `host` for GitHub Enterprise. The tool uses the host's active `gh` account and verifies it against the GraphQL viewer.

The result includes PR metadata, the active viewer's latest relevant review, closing issues, unresolved review threads and check status for the head commit. Each connection has `pageInfo`. Follow its `endCursor` while `hasNextPage` is true, passing it as `threads_cursor`, `issues_cursor` or `checks_cursor` together with the original `headRefOid` as `expected_head_sha`. Follow thread pagination even when a page contains no unresolved threads.
