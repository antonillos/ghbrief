# Repository instructions

## Code language

- Write all generated code in English, including identifiers, comments, and messages emitted by the code.

## Complexity, CRAP, and test separation

- Keep cyclomatic and cognitive complexity low in every function and method (target cyclomatic complexity ≤ 8, hard ceiling ≤ 10; Clippy `cognitive_complexity` threshold ≤ 10). Split validation, CLI argument assembly, response projection, and domain predicates into small, single-purpose helpers rather than growing orchestration functions.
- Control CRAP (Change Risk Anti-Patterns, combining cyclomatic complexity $CC^2$ with uncovered branches): pair every non-trivial branching helper with direct automated tests so new or modified functions stay well below CRAP 15 (target < 8).
- Keep production source under `src/` free of `#[cfg(test)]` modules; place unit and integration test suites in dedicated files under `tests/`.

## MCP tool results

- Return every tool result as a JSON object in MCP `structuredContent`. Use `CallToolResult::structured` for successful results.
- Return tool execution failures with `CallToolResult::structured_error` and a JSON object containing a `message` field. Preserve MCP `isError: true`.
- Leave protocol errors to the MCP SDK so they retain the standard JSON-RPC error format.

