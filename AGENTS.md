# Repository instructions

## Code language

- Write all generated code in English, including identifiers, comments, and messages emitted by the code.

## Complexity, CRAP, and test separation

- Keep cyclomatic and cognitive complexity low in every function and method (target cyclomatic complexity ≤ 8, hard ceiling ≤ 10; Clippy `cognitive_complexity` threshold ≤ 10). Split validation, CLI argument assembly, response projection, and domain predicates into small, single-purpose helpers rather than growing orchestration functions.
- Control CRAP (Change Risk Anti-Patterns, combining cyclomatic complexity $CC^2$ with uncovered branches): pair every non-trivial branching helper with direct automated tests so new or modified functions stay well below CRAP 15 (target < 8).
- Keep production source under `src/` free of `#[cfg(test)]` modules; place unit and integration test suites in dedicated files under `tests/`.

## Using ghbrief

- Use the shared `ghbrief` skill and the [first-call table](README.md#choose-the-first-call) to select the narrowest call. Check the connected server's tools before relying on a feature in this checkout.
- Use `whoami` to verify the API account. For Git remotes using SSH, verify SSH separately with the host alias from the remote.
- GitHub access is read-only except for authorized `verdict_reconcile` updates. Use GitHub MCP for other authorized writes, with `gh` as the documented fallback.
- Reuse the initial review bundle. Poll `ci_status` with `expected_head_sha` for progress. Reuse known run, attempt, job and artifact IDs. Fetch logs only for evidence gaps.
- Treat `noChecks` as inconclusive. A failing rollup can still have pending jobs. Verify the intended SHA and check merge policy separately.
- When changing a tool, keep its MCP description, input schema, README examples and mocked flows consistent. Check the shared skill for affected routing advice.

## GitHub review snapshots

- When combining PR data from several API calls, pin reads to the same base and head SHAs where possible. If an endpoint reads the current PR by number, recheck both SHAs before returning the combined result.
- Distinguish the API record count from the fetched count and the output limit. Cover page boundaries with mocked API calls. For diff projection, test repository-relative paths, Git-quoted paths, oversized lines, and the sum of emitted patch bytes.

## MCP tool results

- Return every tool result as a JSON object in MCP `structuredContent`. Use `CallToolResult::structured` for successful results.
- Return tool execution failures with `CallToolResult::structured_error` and a JSON object containing a `message` field. Preserve MCP `isError: true`.
- Leave protocol errors to the MCP SDK so they retain the standard JSON-RPC error format.

