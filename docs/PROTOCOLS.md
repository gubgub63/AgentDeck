# Agent protocols — validated 2026-12-18

Both backends run on the user's subscriptions (no API key). The app never touches tokens:
it spawns the official CLI, which is already logged in.

- Claude Code 2.1.352 — `claude auth status` → `authMethod: "claude.ai"`, init event `apiKeySource: "none"`.
- Codex CLI 0.164.0 — `codex login status` → `Logged in using ChatGPT`.

## Claude Code — stream-json over stdio

Spawn (cwd = project/worktree):

```
claude -p --input-format stream-json --output-format stream-json --verbose \
  --include-partial-messages --permission-prompt-tool stdio \
  [--model <alias>] [--permission-mode default|acceptEdits|plan|...] [--resume <session_id>]
```

`--permission-prompt-tool stdio` is required (hidden flag): without it, tools needing approval are
denied silently (`system/permission_denied`).

stdin, one JSON per line:
- user message: `{"type":"user","message":{"role":"user","content":"..."}}`
- approval reply:
  `{"type":"control_response","response":{"subtype":"success","request_id":"<id>","response":{"behavior":"allow","updatedInput":{...}}}}`
  (deny: `"behavior":"deny","message":"..."`)

stdout events (`type` / `subtype`):
- `system/init` → `session_id`, `model`, `tools`, `permissionMode`, `apiKeySource`
- `stream_event` → raw API events (`message_start`, `content_block_delta` with `text_delta`, …)
- `assistant` → full assistant message (text + `tool_use` blocks)
- `user` → tool results
- `control_request` with `request.subtype = "can_use_tool"` → `tool_name`, `input`, `description`, `permission_suggestions`, `tool_use_id`
- `rate_limit_event` → `rate_limit_info`
- `system/status`, `system/post_turn_summary`, `system/hook_*`, `system/thinking_tokens`
- `result` (`success` / error) → end of turn: `session_id`, `usage`, `total_cost_usd`, `is_error`

Process stays alive between turns while stdin is open: send the next `user` line.
History on disk: `~/.claude/projects/<encoded-cwd>/<session_id>.jsonl`.

## Codex — `codex app-server` (JSON-RPC 2.0, one JSON per line, no `Content-Length`)

Full schema: `codex app-server generate-json-schema --out <dir>` (also `generate-ts`).

Handshake:
1. → `initialize` `{clientInfo:{name,title,version}}`
2. → notification `initialized`
3. → `thread/start` `{cwd, model, approvalPolicy:"on-request", sandbox:"read-only"|"workspace-write"|...}` → `result.thread.id`
   (resume: `thread/resume`; list: `thread/list`; read: `thread/read`)
4. → `turn/start` `{threadId, input:[{type:"text",text:"..."}]}`; interrupt: `turn/interrupt`; steer: `turn/steer`

Notifications ←: `turn/started`, `item/started`, `item/agentMessage/delta` (`delta`, `itemId`),
`item/completed` (`item.type`: `userMessage` | `agentMessage` (`phase` commentary/final_answer) |
`reasoning` | `commandExecution` | `fileChange` | …), `turn/diff/updated`, `turn/plan/updated`,
`thread/tokenUsage/updated`, `account/rateLimits/updated` (subscription quota: `primary.usedPercent`,
`resetsAt`), `error`, `turn/completed` (`turn.status`: completed | failed).
Codex `item/commandExecution/outputDelta` (`itemId`, `delta`) is mapped to `ToolOutput`.

Server requests ← (reply with JSON-RPC `result`):
- `item/commandExecution/requestApproval` → `{"decision":"accept"|"acceptForSession"|"decline"|...}`
- `item/fileChange/requestApproval` → `{"decision": ...}`
- also `item/permissions/requestApproval`, `item/tool/requestUserInput`, `mcpServer/elicitation/request`

Models: `model/list`. With a ChatGPT account only `gpt-6-luna` (default) and `gpt-5.6-luna` are
accepted; the user's `~/.codex/config.toml` sets `model = "gpt-6.1-sol"`, which the server rejects
(`model_not_found`) → the app must pass `model` explicitly in `thread/start`.

## Decision

Native protocols for Claude and Codex (both are rich and validated). ACP kept for other agents later.

## Usage limits and autocomplete (validated 2026-12-19)

Normalized into `UsageSnapshot` / `CompletionItem` (see `crates/core`). `fetch_usage()` spawns the CLI
briefly (cwd = `$HOME`, 15 s timeout, killed afterwards), sends no user message and spends no quota.
Fixtures (sanitized): `docs/fixtures/claude-control-responses.jsonl`, `claude-get-usage.json`,
`codex-rate-limits-read.json`, `codex-skills-list.json`, `codex-mcp-status-list.json`.

### Claude (control requests on stdin, answered as `control_response` by `request_id`)

Request shape: `{"type":"control_request","request_id":"<id>","request":{"subtype":"..."}}`; answer in
`response.response`. All work before the first user message and cost no quota. Sent at session start with
fixed ids `agentdeck-init` / `agentdeck-mcp`; they never emit `SessionStarted` (`system/init` still comes
with the first user message).

- `initialize` -> `commands[]` (`name`, `description`, `menuDescription`, `argumentHint`, `builtin`,
  `source` user|synced|null, `aliases`), `agents[]`, `models[]`, `account` (personal: never logged/stored).
- `mcp_status` -> `mcpServers[]` (`name`, `status` connected|needs-auth|failed|..., `transport`, `scope`).
- `get_usage` (~1 s) -> `subscription_type`, `rate_limits.limits[]` (`kind` session|weekly_all|..., `group`,
  `percent`, `percent_precise`, `resets_at` RFC 3339, `severity` normal|warning|critical, `scope`).
  Labels: session -> "5h", `weekly_all` -> "7d", other weekly kinds -> "7d · <Kind>".
  `fetch_usage` runs `claude -p --input-format stream-json --output-format stream-json --verbose` with no prompt.
- In turns, `rate_limit_event.rate_limit_info.unifiedWindows.{five_hour,seven_day}` (`utilization` 0..1,
  `resetsAt` unix s, `status` allowed|allowed_warning|rejected). Mapped to `Usage` (Session/Weekly,
  allowed_warning or a `surpassedThreshold` -> Warning, rejected -> Critical); labels `5h` / `7d`. `RateLimit` is still emitted.

Completion rules (`backend-claude/src/completions.rs`): names starting `__` hidden; `mcp__*` -> McpPrompt;
`builtin` -> Command; `source` user/synced or `plugin:name` -> Skill; else Command; all insert `/name `
(sent as a normal user message, Claude runs the command/skill). Agents -> Agent, insert
`Use the <name> agent to ` (`@agent` does not exist with `-p`). MCP servers -> McpServer (empty insert, status
as reported). Descriptions: `menuDescription` else `description`, first line, 120 chars max. Two
`Completions` events are sent (after `initialize`, then again with MCP servers added): each is the full list.

### Codex (`codex app-server`)

- `account/rateLimits/read` `{}` -> `result.rateLimits` `{primary, secondary|null, planType}`, each window
  `{usedPercent, windowDurationMins, resetsAt (unix s)}`; the same shape arrives in the
  `account/rateLimits/updated` notification (`params.rateLimits`). Labels from the duration: 300 -> 5h,
  10080 -> 7d, 43200 -> Monthly, else `<n>d`/`<n>h`/`<n>m`. Severity: >= 90 Critical, >= 75 Warning.
  `fetch_usage` stamps `fetched_at_ms` before spawn, waits for the `initialize` response, then sends
  `initialized` + `account/rateLimits/read`. No thread.
- After `thread/start|resume`: `skills/list` `{cwds:[cwd]}` -> `data[].skills[]` (`name`, `description`,
  `shortDescription`, `path`, `enabled`) -> enabled skills as Skill (insert `$name `);
  `mcpServerStatus/list` `{}` -> `data[]` (`name`, `authStatus`, `runtimeStatus`) -> McpServer. Status =
  `runtimeStatus` when set; `authenticationRequired`/`notLoggedIn` -> `needs-auth`; with no runtime info,
  `unsupported`/`oAuth`/`bearerToken` -> `configured`. (`unsupported` is returned in practice for servers
  without a login flow, though absent from the schema enum.) No slash commands exist over app-server, so
  no Command items.
- Skill invocation: for each `$name` token in the message (start of text or after whitespace/`([{"'` ,;`,
  chars `[A-Za-z0-9_:-]`, exact match of a known skill), `turn/start.input` gets, after the unchanged text item,
  `{"type":"skill","name":"<name>","path":"<path>"}`. A message sent before `skills/list` answers gets none.
