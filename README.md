# ghbrief

A local Rust MCP server for compact GitHub pull request review context.

Install Rust and GitHub CLI. Authenticate with `gh auth login`, then run `./install.sh` (or build with `cargo build --release` and configure your MCP client to launch the absolute path to `target/release/ghbrief` over stdio). The client must have `gh` on its PATH.

Call `pr_review_bundle` with `{"owner":"octocat","repo":"example","number":42}` or `pr_dispatch_scan` with `{"owner":"octocat","repo":"example"}`. Set `host` for GitHub Enterprise. Both tools use the host's active `gh` account and verify it against the GraphQL viewer, returning structured JSON in MCP `structuredContent`. Bot logins returned by GraphQL (such as `dependabot`) are normalized to their canonical `<login>[bot]` form.

## `pr_review_bundle`

On the initial page, `pr_review_bundle` returns:

- **PR metadata:** number, title, body, URL, state, `isDraft`, `mergeable`, `reviewDecision`, author login, `baseRefName`, `baseRefOid`, `headRefName`, `headRefOid`, and `viewerReactions`.
- **`branchComparison`:** `aheadBy`, `behindBy`, `compareStatus` (`ahead`, `behind`, `identical`, or `diverged`), and `mergeBaseSha` against the live base branch tip.
- **Reviews:** the active viewer's latest submitted review (`viewerReview`) and GitHub Copilot's latest review (`copilotReview`, with reviewed commit SHA).
- **`viewerComments`:** human PR conversation comments authored by or mentioning the active viewer, quoting/linking prior comments or reviews, or involving Dependabot (excluding automated bot chatter other than Dependabot, single-line slash commands, and bounding minimized comment bodies to 500 characters with `bodyTruncated: true`).
- **`closingIssuesReferences`:** linked closing issues (`number`, `url`, `state`).
- **`reviewThreads`:** unresolved inline review threads with thread metadata and up to 10 comments (`databaseId`, `url`, `author`, `body`, `createdAt`).
- **`checks`:** head-commit rollup state with `SKIPPED` and `SUCCESS` contexts aggregated in `contexts.summary`, keeping failed or pending contexts expanded in `contexts.nodes`.

### Pagination (`pr_review_bundle`)

Each paginated connection exposes `pageInfo`:

- Forward sections (`reviewThreads`, `checks.contexts`, `closingIssuesReferences`): while `hasNextPage` is `true`, pass `endCursor` as `threads_cursor`, `checks_cursor`, or `issues_cursor`. Follow `threads_cursor` even when a page contains no unresolved threads.
- Backward section (`viewerComments`): while `hasPreviousPage` is `true`, pass `startCursor` as `comments_cursor` to read older conversation comments.

Always pass the original `headRefOid` as `expected_head_sha` with any continuation cursor. Continuation requests fetch only the requested section(s) plus `headRefOid` verification.

## `pr_dispatch_scan`

Scans open pull requests in ascending creation order (`CREATED_AT`) for queue selection and scheduled review dispatch:

- Excludes draft PRs by default (`include_drafts: true` includes them) and reports `summary` counts (`bump`, `code`, `draftSkipped`).
- Classifies `dependabot[bot]` PRs as `kind: "bump"` and all other authors as `kind: "code"`.
- Returns `branchComparison` (`aheadBy`, `behindBy`, `compareStatus`, `mergeBaseSha`) concurrently against each PR's live base branch tip.
- Includes `viewerReview`, `viewerApprovedCurrentHead`, `activeViewerReactions` (reaction names currently set by the active viewer), and `checksState` for `headRefOid`.
- Paginate with `cursor` set to `pullRequests.pageInfo.endCursor` while `hasNextPage` is `true`, even if all entries on a page were skipped drafts.

