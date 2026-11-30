# ghbrief

A local Rust MCP server for compact GitHub pull request review context.

Install Rust and GitHub CLI. Authenticate with `gh auth login`, then run `./install.sh` (or build with `cargo build --release` and configure your MCP client to launch the absolute path to `target/release/ghbrief` over stdio). The client must have `gh` on its PATH.

Call `pr_review_bundle` with `{"owner":"octocat","repo":"example","number":42}`. Set `host` for GitHub Enterprise. The tool uses the host's active `gh` account and verifies it against the GraphQL viewer, returning structured JSON in MCP `structuredContent`.

## Included sections

On the initial page, `pr_review_bundle` returns:

- **PR metadata:** number, title, body, URL, state, `isDraft`, `mergeable`, `reviewDecision`, author login, `baseRefName`, `baseRefOid`, `headRefName`, `headRefOid`, and `viewerReactions`.
- **`branchComparison`:** `aheadBy`, `behindBy`, `compareStatus` (`ahead`, `behind`, `identical`, or `diverged`), and `mergeBaseSha` against the live base branch tip.
- **Reviews:** the active viewer's latest submitted review (`viewerReview`) and GitHub Copilot's latest review (`copilotReview`, with reviewed commit SHA).
- **`viewerComments`:** human PR conversation comments authored by or mentioning the active viewer, quoting/linking prior comments or reviews, or involving Dependabot (excluding automated bot chatter other than Dependabot, single-line slash commands, and bounding minimized comment bodies to 500 characters with `bodyTruncated: true`).
- **`closingIssuesReferences`:** linked closing issues (`number`, `url`, `state`).
- **`reviewThreads`:** unresolved inline review threads with thread metadata and up to 10 comments (`databaseId`, `url`, `author`, `body`, `createdAt`).
- **`checks`:** head-commit rollup state with `SKIPPED` and `SUCCESS` contexts aggregated in `contexts.summary`, keeping failed or pending contexts expanded in `contexts.nodes`.

## Pagination

Each paginated connection exposes `pageInfo`:

- Forward sections (`reviewThreads`, `checks.contexts`, `closingIssuesReferences`): while `hasNextPage` is `true`, pass `endCursor` as `threads_cursor`, `checks_cursor`, or `issues_cursor`. Follow `threads_cursor` even when a page contains no unresolved threads.
- Backward section (`viewerComments`): while `hasPreviousPage` is `true`, pass `startCursor` as `comments_cursor` to read older conversation comments.

Always pass the original `headRefOid` as `expected_head_sha` with any continuation cursor. Continuation requests fetch only the requested section(s) plus `headRefOid` verification.

