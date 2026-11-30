# Repository instructions

## MCP tool results

- Return every tool result as a JSON object in MCP `structuredContent`. Use `CallToolResult::structured` for successful results.
- Return tool execution failures with `CallToolResult::structured_error` and a JSON object containing a `message` field. Preserve MCP `isError: true`.
- Leave protocol errors to the MCP SDK so they retain the standard JSON-RPC error format.
