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

Server requests ← (reply with JSON-RPC `result`):
- `item/commandExecution/requestApproval` → `{"decision":"accept"|"acceptForSession"|"decline"|...}`
- `item/fileChange/requestApproval` → `{"decision": ...}`
- also `item/permissions/requestApproval`, `item/tool/requestUserInput`, `mcpServer/elicitation/request`

Models: `model/list`. With a ChatGPT account only `gpt-6-luna` (default) and `gpt-5.6-luna` are
accepted; the user's `~/.codex/config.toml` sets `model = "gpt-6.1-sol"`, which the server rejects
(`model_not_found`) → the app must pass `model` explicitly in `thread/start`.

## Decision

Native protocols for Claude and Codex (both are rich and validated). ACP kept for other agents later.
